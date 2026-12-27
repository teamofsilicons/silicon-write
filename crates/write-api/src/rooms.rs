//! Live docs. Every open doc is one Yjs document in memory (a "room"); everyone connected to it
//! shares it through the y-websocket protocol, and every change any of them (or the service, on
//! someone's behalf) makes is stored as the update its transaction made, with its author, in order.
//!
//! - Each Yjs client id belongs to exactly one account (`doc_clients`), which is how "who wrote
//!   this" works. A connection can't write as a client id another account owns.
//! - Server edits (a Silicon's edit, a restore, a suggestion accepted) are made on a copy of the doc
//!   with a fresh client id for the author, then merged in: they arrive like anyone's typing.
//! - Viewers can't change the doc. Commenters can only add or remove their own suggestions.
//!
//! Several copies of the service may have the same doc open. The numbered list in `doc_updates` is the
//! doc; a room is this copy's reading of it.
//!
//! - A change ([`RoomState::begin`] to [`RoomState::commit`]) locks the doc's row, takes over what is
//!   newer in the list, is checked against that, is stored under the next number and commits, all on
//!   one database connection. Memory moves on only after the commit, and only then is anything sent.
//! - Nothing asks the pool for a connection while it holds one, and nothing waits for a room while it
//!   holds one: with five connections per copy, either could stop everybody.
//! - The other copies are told afterwards, and look at the numbers in the doc's row ([`shared`]).
//! - Who may do what is checked again before anything newer than a change of access is sent or stored:
//!   the row's `access_version` says so.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message as WsMessage, WebSocket};
use futures::{FutureExt, SinkExt, StreamExt};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use tokio::sync::{Mutex, Notify, OnceCell, mpsc};
use write_doc::ydoc;
use yrs::encoding::read::Cursor;
use yrs::sync::{AwarenessUpdate, Message, MessageReader, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::{Encode, Encoder, EncoderV1};
use yrs::{ReadTxn, StateVector, Transact, Update};

use crate::access::Role;
use crate::accounts::{self, Account};
use crate::database::MAY_TAKE_LONG;
use crate::error::{ApiError, ApiResult};
use crate::events::journal::{self, Position};
use crate::ids;
use crate::state::AppState;

/// Server-to-client JSON messages travel as y-websocket message type 100.
pub const MSG_EVENT: u8 = 100;
/// A room nobody has open is forgotten after this.
const IDLE: Duration = Duration::from_secs(600);
/// Something is sent on every live connection this often: a load balancer closes a silent one, and so does y-websocket
/// (after 30 seconds, and it doesn't see pings).
const SIGN_OF_LIFE: Duration = Duration::from_secs(20);
/// A browser that hasn't even answered pings for this long is gone.
const GONE: Duration = Duration::from_secs(65);
/// At most this many messages of one connection are saved together, and no more once they have this many bytes.
const TOGETHER: usize = 500;
const TOGETHER_BYTES: usize = 1024 * 1024;
/// A doc with more bytes than this takes a while to change.
const LARGE: usize = 1024 * 1024;
/// Search follows this long after a change, so that it isn't done for every key pressed.
const INDEX_AFTER: Duration = Duration::from_millis(1500);
/// The code of an [`ApiError`] that means: nothing was stored, make the same change again.
const RACED: &str = "raced";

mod draft;
mod people;
pub mod shared;
mod validation;

use draft::Draft;
pub(crate) use people::look;

fn access_closed() -> WsMessage {
    WsMessage::Close(Some(CloseFrame {
        code: 4403,
        reason: "You no longer have access to this doc.".into(),
    }))
}

/// This copy is stopping: another one takes over.
fn restarting() -> WsMessage {
    WsMessage::Close(Some(CloseFrame {
        code: 1012,
        reason: "Restarting. Connect again.".into(),
    }))
}

/// Something went wrong here, not with what the browser sent. It connects again and sends what isn't stored.
fn try_again() -> WsMessage {
    WsMessage::Close(Some(CloseFrame {
        code: 1013,
        reason: "Connect again in a moment.".into(),
    }))
}

/// A database error before the commit: nothing is stored. When the same change can work now, it is made again: the
/// connection broke, or a copy of the version before this one, which doesn't lock the doc's row, was faster with a
/// number.
fn before_commit(error: sqlx::Error) -> ApiError {
    let again = match &error {
        sqlx::Error::Io(_) | sqlx::Error::Protocol(_) => true,
        sqlx::Error::Database(e) => e.code().is_some_and(|code| {
            matches!(code.as_ref(), "23505" | "40P01" | "40001" | "55P03") || code.starts_with("57P") || code.starts_with("08")
        }),
        _ => false,
    };
    match error {
        error if again => {
            tracing::info!(%error, "a change is made again");
            raced()
        }
        sqlx::Error::PoolTimedOut => ApiError::unavailable("Silicon Write is busy.").hint("Try again in a moment."),
        // This copy stood still or needed too long, and Postgres gave the doc back (`database.rs`).
        sqlx::Error::Database(e) if e.code().as_deref() == Some("25P03") => {
            ApiError::unavailable("Saving this change took too long.").hint("Nothing was saved. Try again, with a smaller change if you can.")
        }
        error => error.into(),
    }
}

fn raced() -> ApiError {
    ApiError::new(axum::http::StatusCode::SERVICE_UNAVAILABLE, RACED, "This doc is busy.").hint("Try again in a moment.")
}

/// Whether to make the change once more after `error`, having waited a little, longer each time.
async fn once_more(error: &ApiError, tries: &mut u32) -> bool {
    *tries += 1;
    if error.code != RACED || *tries > 8 {
        return false;
    }
    tokio::time::sleep(some_ms(10, 40) * *tries).await;
    true
}

/// Somewhere between the two, so that not everybody does something in the same moment.
fn some_ms(from: u64, to: u64) -> Duration {
    Duration::from_millis(rand::random_range(from..to))
}

/// The doc's number for who may open it, as a caller finds it who was just allowed to change the doc.
async fn access_now(state: &AppState, doc_id: &str) -> ApiResult<i64> {
    let mut tries = 0;
    loop {
        match sqlx::query_scalar("select access_version from docs where id = $1").bind(doc_id).fetch_optional(&state.db).await {
            Ok(access) => return access.ok_or_else(|| ApiError::not_found("This doc")),
            Err(error) => {
                let error = before_commit(error);
                if !once_more(&error, &mut tries).await {
                    return Err(settled(error));
                }
            }
        }
    }
}

/// `raced` is only for in here.
fn settled(mut error: ApiError) -> ApiError {
    if error.code == RACED {
        error.code = "unavailable";
    }
    error
}

#[derive(Default)]
pub struct Rooms {
    map: std::sync::Mutex<HashMap<String, Arc<OnceCell<Arc<Room>>>>>,
    pub notifications: crate::ting::sessions::Sessions,
    pub shared: shared::Shared,
}

pub struct Room {
    pub doc_id: String,
    pub inner: Mutex<RoomState>,
    /// When the room was last asked for (milliseconds), so an idle room is never dropped while a request is about to
    /// use it.
    touched: AtomicU64,
    /// Live connections and event streams. Only a room with some follows the other copies; any other is brought up to
    /// date when it is asked for.
    people: AtomicUsize,
    signals: Arc<Signals>,
}

/// What wakes the tasks that follow a room ([`shared::follow`]), and what they are told.
#[derive(Default)]
struct Signals {
    /// The doc's row may have moved on.
    behind: Notify,
    /// Someone's read marks changed on another copy.
    marks: AtomicBool,
    /// This copy's people or their cursors changed.
    publish: Notify,
    /// The table may have lost this copy's people: all of them are written again.
    publish_all: AtomicBool,
    /// Another copy's did.
    look: Notify,
    /// What is in memory no longer matches what's stored: the room is loaded again on next use, and everyone
    /// reconnects (their editors send what isn't stored).
    stale: AtomicBool,
}

impl Drop for Room {
    fn drop(&mut self) {
        // Its followers see that it is gone, and end.
        self.signals.behind.notify_one();
        self.signals.publish.notify_one();
        self.signals.look.notify_one();
    }
}

impl Room {
    fn touch(&self) {
        self.touched.store(now_ms(), Ordering::Relaxed);
    }

    fn stale(&self) -> bool {
        self.signals.stale.load(Ordering::Relaxed)
    }

    /// Nobody follows it: it is brought up to date when someone asks for it.
    fn deserted(&self) -> bool {
        self.people.load(Ordering::Relaxed) == 0
    }
}

/// Counts a connection or a stream as long as it lives.
pub struct Here {
    room: Arc<Room>,
    _person: shared::Person,
}

impl Here {
    pub fn new(state: &AppState, room: &Arc<Room>) -> Here {
        if room.people.fetch_add(1, Ordering::Relaxed) == 0 {
            // Nobody followed who is on the other copies until now.
            room.signals.look.notify_one();
        }
        Here { room: room.clone(), _person: state.rooms.shared.person() }
    }
}

impl Here {
    pub fn is_in(&self, room: &Arc<Room>) -> bool {
        Arc::ptr_eq(&self.room, room)
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        self.room.touch();
        self.room.people.fetch_sub(1, Ordering::Relaxed);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct Conn {
    pub tx: mpsc::UnboundedSender<WsMessage>,
    pub account: Option<Account>,
    caller: Option<crate::auth::Caller>,
    pub role: Role,
    /// Awareness client ids this connection announced.
    pub awareness: HashSet<u64>,
}

pub struct RoomState {
    pub ydoc: yrs::Doc,
    /// The numbers of the doc's row as this room knows it: its text, its other events, and who may open it.
    pub seq: i64,
    event_seq: i64,
    access: i64,
    gate: i64,
    /// Yjs client id → account uuid.
    pub clients: HashMap<u64, String>,
    pub conns: HashMap<u64, Conn>,
    awareness: HashMap<u64, (u32, String)>,
    /// Authenticated HTTP event streams that explicitly joined the document.
    joined: HashMap<u64, (Account, crate::auth::Caller)>,
    /// Who has the doc open on other copies, by the Yjs client they show themselves as.
    others: HashMap<u64, people::Other>,
    /// What the other copies were told about this copy's people.
    published: HashMap<u64, people::Shown>,
    /// Wakes the event streams.
    changed: Arc<Notify>,
    /// Stored, but not sent yet: nothing is sent while a database connection is held.
    outbox: Vec<Outgoing>,
    /// Someone wrote here for the first time, so everybody needs the list of authors before the next update.
    authors_due: bool,
    pub deleted: bool,
    signals: Arc<Signals>,
}

/// Which of this copy's connections a message is for.
#[derive(Clone, Copy, PartialEq, Debug)]
enum To {
    Everyone,
    /// Who may see the history: they get every update as it is stored.
    Editors,
    /// Everyone else, when an update has text in it that is deleted by now.
    Readers,
    Commenters,
}

impl To {
    fn includes(self, role: Role) -> bool {
        match self {
            To::Everyone => true,
            To::Editors => role >= Role::Editor,
            To::Readers => role < Role::Editor,
            To::Commenters => role >= Role::Commenter,
        }
    }
}

struct Outgoing {
    bytes: Vec<u8>,
    to: To,
    /// The connection it came from.
    skip: Option<u64>,
}

/// The doc's row, as far as a room follows it.
struct Head {
    seq: i64,
    event_seq: i64,
    access: i64,
    gate: i64,
    deleted: bool,
}

impl Head {
    async fn read(db: &mut PgConnection, doc_id: &str, lock: bool) -> sqlx::Result<Option<Head>> {
        // `no key update` is enough to keep other changes out, and lets comments on the doc be written meanwhile.
        let sql = if lock {
            "select seq, event_seq, access_version, email_gate_version, deleted_at is not null from docs where id = $1 for no key update"
        } else {
            "select seq, event_seq, access_version, email_gate_version, deleted_at is not null from docs where id = $1"
        };
        let row: Option<(i64, i64, i64, i64, bool)> = sqlx::query_as(sql).bind(doc_id).fetch_optional(db).await?;
        Ok(row.map(|(seq, event_seq, access, gate, deleted)| Head { seq, event_seq, access, gate, deleted }))
    }
}

/// What a stored change was made by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    Live,
    Edit,
    Create,
    Import,
    Restore,
    Suggestion,
    Review,
    Undo,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Origin::Live => "live",
            Origin::Edit => "edit",
            Origin::Create => "create",
            Origin::Import => "import",
            Origin::Restore => "restore",
            Origin::Suggestion => "suggestion",
            Origin::Review => "review",
            Origin::Undo => "undo",
        }
    }
}

fn encode(message: &Message) -> Vec<u8> {
    let mut encoder = EncoderV1::new();
    message.encode(&mut encoder);
    encoder.to_vec()
}

pub fn event_message(value: &Value) -> Vec<u8> {
    encode(&Message::Custom(
        MSG_EVENT,
        serde_json::to_vec(value).unwrap_or_default(),
    ))
}

impl Rooms {
    /// The room for a doc, loading it from storage when nobody has it open. It may be a moment behind the other
    /// copies; [`Rooms::get`] isn't.
    pub async fn open(&self, state: &AppState, doc_id: &str) -> ApiResult<Arc<Room>> {
        let cell = {
            let mut map = self.map.lock().unwrap();
            if map.get(doc_id).and_then(|cell| cell.get()).is_some_and(|room| room.stale()) {
                map.remove(doc_id);
            }
            map.entry(doc_id.to_owned()).or_default().clone()
        };
        match cell.get_or_try_init(|| load(state, doc_id)).await {
            Ok(room) => {
                room.touch();
                Ok(room.clone())
            }
            Err(error) => {
                let mut map = self.map.lock().unwrap();
                // Whoever waited for the same cell loads the doc now. Their room must stay in the map, or nobody would
                // tell it about changes. Two holders are the map and this call.
                let alone = Arc::strong_count(&cell) == 2;
                if alone && map.get(doc_id).is_some_and(|c| Arc::ptr_eq(c, &cell) && c.get().is_none()) {
                    map.remove(doc_id);
                }
                Err(error)
            }
        }
    }

    /// The room for a doc, with everything that any copy has stored until now.
    pub async fn get(&self, state: &AppState, doc_id: &str) -> ApiResult<Arc<Room>> {
        for _ in 0..3 {
            let room = self.open(state, doc_id).await?;
            let mut inner = room.inner.lock().await;
            if room.stale() {
                continue;
            }
            inner.catch_up(state, doc_id).await?;
            if !room.stale() {
                drop(inner);
                return Ok(room);
            }
        }
        Err(ApiError::unavailable("This doc is being reloaded.").hint("Try again in a moment."))
    }

    fn opened(&self, doc_id: &str) -> Option<Arc<Room>> {
        self.map.lock().unwrap().get(doc_id)?.get().filter(|room| !room.stale()).cloned()
    }

    fn all(&self) -> Vec<Arc<Room>> {
        self.map.lock().unwrap().values().filter_map(|cell| cell.get().cloned()).collect()
    }

    /// Brings the doc's room up to date and tells its people, if this copy has it open.
    async fn refresh(&self, state: &AppState, doc_id: &str) {
        if let Some(room) = self.opened(doc_id)
            && let Err(e) = room.inner.lock().await.catch_up(state, doc_id).await
        {
            tracing::warn!(doc = %doc_id, error = %e.message, "couldn't bring a doc up to date");
            room.signals.behind.notify_one();
        }
    }

    /// Sends a JSON event to everyone with the doc open, on every copy.
    pub async fn notify(&self, state: &AppState, doc_id: &str, event: Value) {
        let kind = event["type"].as_str().unwrap_or("");
        if kind == "meta" {
            let stored = match state.db.acquire().await {
                Ok(mut db) => journal::record(&mut db, doc_id, &event).await,
                Err(e) => Err(e),
            };
            if let Err(error) = stored {
                tracing::warn!(doc = %doc_id, %error, "couldn't record a change of a doc's details");
            }
            self.announce(state, doc_id, kind).await;
        } else {
            // Someone read a thread: their other tabs look again. Nothing to keep.
            self.shared.hint(state, doc_id, kind);
            self.shared.tell('t', doc_id);
            if let Some(room) = self.opened(doc_id) {
                room.inner.lock().await.threads_changed();
            }
        }
    }

    /// After an event was stored with [`journal::record`]: everyone with the doc open hears of it.
    pub async fn announce(&self, state: &AppState, doc_id: &str, kind: &str) {
        self.shared.hint(state, doc_id, kind);
        self.shared.tell('e', doc_id);
        self.refresh(state, doc_id).await;
    }

    /// Recomputes every connection's role after sharing changed; connections that lost access are closed. From when
    /// this returns, no copy takes a change from them or sends them one.
    pub async fn recheck(&self, state: &AppState, doc_id: &str) {
        self.shared.hint(state, doc_id, "meta");
        for pause in [50, 250, 1000] {
            match sqlx::query("update docs set access_version = access_version + 1 where id = $1").bind(doc_id).execute(&state.db).await {
                Ok(_) => break,
                Err(error) => {
                    tracing::warn!(doc = %doc_id, %error, "couldn't tell the other copies that access changed");
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                }
            }
        }
        self.shared.tell('a', doc_id);
        self.refresh(state, doc_id).await;
    }

    /// Recheck live readers when the owner enables or changes email collection (the doc's `email_gate_version` did).
    pub async fn require_email(&self, state: &AppState, doc_id: &str) {
        self.shared.tell('a', doc_id);
        self.refresh(state, doc_id).await;
    }

    /// Forgets a room (after its doc is permanently deleted).
    pub async fn drop_room(&self, doc_id: &str) {
        self.shared.tell('a', doc_id);
        let room = self.opened(doc_id);
        self.map.lock().unwrap().remove(doc_id);
        if let Some(room) = room {
            room.inner.lock().await.gone();
        }
    }

    /// Drops rooms nobody has had open for a while.
    fn forget_idle(&self) {
        let recently = now_ms().saturating_sub(IDLE.as_millis() as u64);
        self.map.lock().unwrap().retain(|_, cell| {
            cell.get().is_none_or(|room| {
                !room.stale() && (!room.deserted() || room.touched.load(Ordering::Relaxed) > recently)
            })
        });
    }
}

/// A doc put together from what is stored: the newest checkpoint and the changes after it. Also the numbers of that
/// checkpoint and of the last change.
pub async fn stored(db: &mut PgConnection, doc_id: &str) -> ApiResult<(yrs::Doc, i64, i64)> {
    let ydoc = ydoc::new_ydoc(1);
    let checkpoint: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "select seq, state from doc_checkpoints where doc_id = $1 order by seq desc limit 1",
    )
    .bind(doc_id)
    .fetch_optional(&mut *db)
    .await?;
    let from = checkpoint.as_ref().map(|c| c.0).unwrap_or(0);
    let updates: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "select seq, update from doc_updates where doc_id = $1 and seq > $2 order by seq",
    )
    .bind(doc_id)
    .bind(from)
    .fetch_all(&mut *db)
    .await?;
    {
        let mut txn = ydoc.transact_mut();
        if let Some((_, bytes)) = &checkpoint {
            txn.apply_update(Update::decode_v1(bytes).map_err(ApiError::internal)?)
                .map_err(ApiError::internal)?;
        }
        for (_, bytes) in &updates {
            txn.apply_update(Update::decode_v1(bytes).map_err(ApiError::internal)?)
                .map_err(ApiError::internal)?;
        }
    }
    let last = updates.last().map(|u| u.0).unwrap_or(from);
    if updates.len() as i64 != last - from {
        tracing::error!(doc = %doc_id, from, last, found = updates.len(), "changes are missing from a doc's list");
    }
    Ok((ydoc, from, last))
}

async fn load(state: &AppState, doc_id: &str) -> ApiResult<Arc<Room>> {
    let mut db = state.db.acquire().await?;
    // The row comes first: whatever is stored while the rest is read is in there already, or taken over later.
    let mut head = Head::read(&mut db, doc_id, false).await?.ok_or_else(|| ApiError::not_found("This doc"))?;
    let (ydoc, _, last) = stored(&mut db, doc_id).await?;
    head.seq = head.seq.max(last);
    let clients: Vec<(i64, String)> =
        sqlx::query_as("select client_id, author_uuid from doc_clients where doc_id = $1")
            .bind(doc_id)
            .fetch_all(&mut *db)
            .await?;
    drop(db);
    let signals = Arc::new(Signals::default());
    let room = Arc::new(Room {
        doc_id: doc_id.to_owned(),
        touched: AtomicU64::new(now_ms()),
        people: AtomicUsize::new(0),
        signals: signals.clone(),
        inner: Mutex::new(RoomState::new(ydoc, &head, clients.into_iter().map(|(c, a)| (c as u64, a)).collect(), signals)),
    });
    shared::follow(state, &room);
    // Who is on the other copies.
    room.signals.look.notify_one();
    Ok(room)
}

impl RoomState {
    fn new(ydoc: yrs::Doc, head: &Head, clients: HashMap<u64, String>, signals: Arc<Signals>) -> RoomState {
        RoomState {
            ydoc,
            seq: head.seq,
            event_seq: head.event_seq,
            access: head.access,
            gate: head.gate,
            clients,
            conns: HashMap::new(),
            awareness: HashMap::new(),
            joined: HashMap::new(),
            others: HashMap::new(),
            published: HashMap::new(),
            changed: Arc::new(Notify::new()),
            outbox: vec![],
            authors_due: false,
            deleted: head.deleted,
            signals,
        }
    }

    /// Where the doc's events are now, as a cursor holds it.
    pub fn position(&self) -> Position {
        Position { seq: self.seq, other: self.event_seq }
    }

    /// Is notified whenever an event stream may have something to say.
    pub fn changed(&self) -> Arc<Notify> {
        self.changed.clone()
    }

    fn wake(&self) {
        self.changed.notify_waiters();
    }

    fn send(&self, bytes: &[u8], to: To, skip: Option<u64>) {
        for (id, conn) in &self.conns {
            if Some(*id) != skip && to.includes(conn.role) {
                let _ = conn.tx.send(WsMessage::Binary(bytes.to_vec().into()));
            }
        }
    }

    fn threads_changed(&self) {
        self.send(&event_message(&json!({ "type": "threads" })), To::Commenters, None);
    }

    /// Everything this room knows is wrong or useless: everyone reconnects, and the next use loads it again.
    fn spoil(&mut self) {
        self.signals.stale.store(true, Ordering::Relaxed);
        for conn in self.conns.values() {
            let _ = conn.tx.send(try_again());
        }
        self.wake();
    }

    /// The doc was deleted for good.
    fn gone(&mut self) {
        for conn in self.conns.values() {
            let _ = conn.tx.send(WsMessage::Binary(
                event_message(&json!({ "type": "role", "role": null })).into(),
            ));
            let _ = conn.tx.send(access_closed());
        }
        let everyone: Vec<u64> = self.conns.keys().copied().collect();
        for id in everyone {
            self.remove_connection(id);
        }
        self.deleted = true;
        self.signals.stale.store(true, Ordering::Relaxed);
        self.wake();
    }

    pub fn read(&self) -> write_doc::Doc {
        ydoc::read_doc(&self.ydoc)
    }

    pub(crate) fn full_state(&self) -> Vec<u8> {
        self.ydoc
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    // ---- Following the stored list -------------------------------------------------------

    /// Takes over what any copy stored, and tells this copy's people. Holds a database connection only while it reads.
    async fn catch_up(&mut self, state: &AppState, doc_id: &str) -> ApiResult<()> {
        for _ in 0..5 {
            let mut db = state.db.acquire().await?;
            let Some(head) = Head::read(&mut db, doc_id, false).await? else {
                drop(db);
                self.gone();
                return Err(ApiError::not_found("This doc"));
            };
            if self.may_go_on(&head) {
                let pulled = self.pull(&mut db, doc_id, &head).await;
                drop(db);
                self.flush(state).await;
                return pulled;
            }
            drop(db);
            self.recheck_people(state, doc_id, &head).await?;
        }
        Err(ApiError::unavailable("This doc's sharing keeps changing.").hint("Try again in a moment."))
    }

    /// Whether the roles in here were decided with the access the doc has now. If not, nothing newer may be stored for
    /// these people or sent to them before [`RoomState::recheck_people`].
    fn may_go_on(&self, head: &Head) -> bool {
        head.access == self.access && head.gate == self.gate
    }

    /// Reads everything after this room's numbers, up to those of `head`. What it sends waits in the outbox.
    async fn pull(&mut self, db: &mut PgConnection, doc_id: &str, head: &Head) -> ApiResult<()> {
        if head.seq < self.seq || head.event_seq < self.event_seq {
            // Only if the database itself went back in time.
            tracing::error!(doc = %doc_id, here = self.seq, stored = head.seq, "a doc is behind what this copy has seen");
            self.spoil();
            return Err(ApiError::unavailable("This doc is being reloaded.").hint("Try again in a moment."));
        }
        if head.seq > self.seq {
            let rows: Vec<Vec<u8>> = sqlx::query_scalar("select update from doc_updates where doc_id = $1 and seq > $2 and seq <= $3 order by seq")
                .bind(doc_id)
                .bind(self.seq)
                .bind(head.seq)
                .fetch_all(&mut *db)
                .await
                .map_err(before_commit)?;
            if rows.len() as i64 != head.seq - self.seq {
                tracing::error!(doc = %doc_id, from = self.seq, to = head.seq, found = rows.len(), "changes are missing from a doc's list");
            }
            let mut writers: Vec<i64> = vec![];
            for row in &rows {
                for client in write_doc::history::update_clients(row)? {
                    if !self.clients.contains_key(&client) && !writers.contains(&(client as i64)) {
                        writers.push(client as i64);
                    }
                }
            }
            let owners: Vec<(i64, String)> = if writers.is_empty() {
                vec![]
            } else {
                sqlx::query_as("select client_id, author_uuid from doc_clients where doc_id = $1 and client_id = any($2)")
                    .bind(doc_id)
                    .bind(&writers)
                    .fetch_all(&mut *db)
                    .await
                    .map_err(before_commit)?
            };
            self.advance(rows, owners.into_iter().map(|(c, a)| (c as u64, a)).collect(), head.seq, None)?;
        }
        if head.event_seq > self.event_seq {
            let events = journal::others(db, doc_id, self.event_seq, head.event_seq).await.map_err(before_commit)?;
            if events.len() as i64 != head.event_seq - self.event_seq {
                // More than is kept: whoever shows comments or details reads them again.
                for (kind, to) in [("threads", To::Commenters), ("meta", To::Everyone)] {
                    self.outbox.push(Outgoing { bytes: event_message(&json!({ "type": kind })), to, skip: None });
                }
            }
            for (_, _, mut event) in events {
                let comments = event["type"] == "comments";
                if comments {
                    event["type"] = json!("threads");
                }
                let to = if comments { To::Commenters } else { To::Everyone };
                self.outbox.push(Outgoing { bytes: event_message(&event), to, skip: None });
            }
            self.event_seq = head.event_seq;
        }
        self.deleted = head.deleted;
        Ok(())
    }

    /// Moves the doc in memory on by stored updates, and puts them in the outbox. Doesn't wait for anything, so
    /// memory never has half of it.
    fn advance(&mut self, updates: Vec<Vec<u8>>, owners: Vec<(u64, String)>, seq: i64, skip: Option<u64>) -> ApiResult<()> {
        let before = self.ydoc.transact().state_vector();
        let applied = (|| -> ApiResult<Vec<_>> {
            let mut inserted = vec![];
            for update in &updates {
                let update = Update::decode_v1(update).map_err(ApiError::internal)?;
                inserted.push(update.insertions(true));
                self.ydoc.transact_mut().apply_update(update).map_err(ApiError::internal)?;
            }
            Ok(inserted)
        })();
        let inserted = match applied {
            Ok(inserted) => inserted,
            Err(error) => {
                self.spoil();
                return Err(error);
            }
        };
        self.seq = seq;
        self.authors_due |= !owners.is_empty();
        self.clients.extend(owners);
        // An offline editor with GC disabled can send text it already deleted, and a copy that catches up can read
        // text that was deleted a moment later. That belongs to the history, which is for editors, like versions:
        // everyone else gets the same change without it.
        let mut readers = None;
        if self.conns.values().any(|c| c.role < Role::Editor) {
            let deleted = self.ydoc.transact().snapshot().delete_set;
            if inserted.iter().any(|new| new.diff(&deleted) != *new) {
                match write_doc::history::without_history(&self.full_state()) {
                    Ok(clean) => readers = Some(clean.transact().encode_state_as_update_v1(&before)),
                    Err(error) => {
                        self.spoil();
                        return Err(ApiError::internal(error));
                    }
                }
            }
        }
        let to = if readers.is_some() { To::Editors } else { To::Everyone };
        for update in updates.into_iter().map(|u| (u, to)).chain(readers.map(|u| (u, To::Readers))) {
            self.outbox.push(Outgoing { bytes: encode(&Message::Sync(SyncMessage::Update(update.0))), to: update.1, skip });
        }
        Ok(())
    }

    /// Whether nothing waits. A request that broke off can leave something here.
    fn all_sent(&self) -> bool {
        self.outbox.is_empty() && !self.authors_due
    }

    /// Sends what waits. Never called while a database connection is held: naming the authors may need one.
    async fn flush(&mut self, state: &AppState) {
        if self.all_sent() {
            return;
        }
        // The browser attributes an update as it arrives, so new writers are named first.
        if self.authors_due {
            match self.authors_event(state).await {
                Ok(bytes) => {
                    self.send(&bytes, To::Everyone, None);
                    self.authors_due = false;
                }
                Err(error) => tracing::warn!(error = %error.message, "couldn't name a doc's authors"),
            }
        }
        for out in std::mem::take(&mut self.outbox) {
            self.send(&out.bytes, out.to, out.skip);
        }
        self.wake();
    }

    /// Decides again what everyone here may do, after access to the doc changed on any copy.
    async fn recheck_people(&mut self, state: &AppState, doc_id: &str, head: &Head) -> ApiResult<()> {
        // What waits was stored before that, and was sorted by the roles from before.
        self.flush(state).await;
        let doc = crate::access::load_doc(state, doc_id).await?;
        self.deleted = doc.deleted_at.is_some();
        let gate = head.gate != self.gate && doc.require_email && doc.public_access != "none";
        let mut closed = vec![];
        for (id, conn) in self.conns.iter_mut() {
            if gate {
                let caller = conn.account.as_ref().map(|a| crate::auth::Caller {
                    uuid: a.uuid.clone(), id: a.id.clone(), kind: a.kind.clone(), ..Default::default()
                });
                if crate::visitors::ensure(state, caller.as_ref(), &doc, &axum::http::HeaderMap::new(), false).await.is_err() {
                    let _ = conn.tx.send(WsMessage::Binary(event_message(&json!({"type":"email_required"})).into()));
                    let _ = conn.tx.send(access_closed());
                    closed.push(*id);
                    continue;
                }
            }
            let mut caller = conn.caller.clone();
            if let Some(c) = &mut caller { c.organizations = Default::default(); }
            match crate::access::doc_role(state, caller.as_ref(), &doc).await {
                Ok(Some(role)) => {
                    if role != conn.role {
                        conn.role = role;
                        let _ = conn.tx.send(WsMessage::Binary(
                            event_message(&json!({ "type": "role", "role": role.as_str() })).into(),
                        ));
                    }
                }
                Ok(None) => {
                    let _ = conn.tx.send(WsMessage::Binary(
                        event_message(&json!({ "type": "role", "role": null })).into(),
                    ));
                    let _ = conn.tx.send(access_closed());
                    closed.push(*id);
                }
                // Nobody can say right now. Connecting again asks again.
                Err(_) => {
                    let _ = conn.tx.send(try_again());
                    closed.push(*id);
                }
            }
        }
        for id in closed {
            self.remove_connection(id);
        }
        let joined: Vec<_> = self
            .joined
            .iter()
            .map(|(id, (_, caller))| (*id, caller.clone()))
            .collect();
        for (id, mut caller) in joined {
            caller.organizations = Default::default();
            if !matches!(
                crate::access::doc_role(state, Some(&caller), &doc).await,
                Ok(Some(_))
            ) {
                self.leave(id);
            }
        }
        self.access = head.access;
        self.gate = head.gate;
        self.wake();
        Ok(())
    }

    async fn authors_event(&self, state: &AppState) -> ApiResult<Vec<u8>> {
        let uuids: Vec<String> = self.clients.values().cloned().collect();
        let people = accounts::many(state, &uuids).await?;
        let clients: serde_json::Map<String, Value> = self
            .clients
            .iter()
            .filter_map(|(c, uuid)| {
                people.get(uuid).map(|a| {
                    (
                        c.to_string(),
                        serde_json::to_value(a).unwrap_or(Value::Null),
                    )
                })
            })
            .collect();
        Ok(event_message(
            &json!({ "type": "authors", "clients": clients }),
        ))
    }

    // ---- Changing the doc ----------------------------------------------------------------

    /// Starts a change: from here until [`RoomState::commit`] no other copy can change this doc, and this room is
    /// exactly what is stored. Dropping the transaction gives the doc back unchanged. Everything in between uses the
    /// transaction's connection and no other.
    async fn begin(&mut self, state: &AppState, doc_id: &str) -> ApiResult<Transaction<'static, Postgres>> {
        for _ in 0..5 {
            let mut tx = state.db.begin().await.map_err(before_commit)?;
            let Some(head) = Head::read(&mut tx, doc_id, true).await.map_err(before_commit)? else {
                drop(tx);
                self.gone();
                return Err(ApiError::not_found("This doc"));
            };
            if self.may_go_on(&head) {
                self.pull(&mut tx, doc_id, &head).await?;
                return Ok(tx);
            }
            tx.rollback().await.map_err(before_commit)?;
            self.recheck_people(state, doc_id, &head).await?;
        }
        Err(ApiError::unavailable("This doc's sharing keeps changing.").hint("Try again in a moment."))
    }

    fn draft(&self) -> ApiResult<Draft> {
        Draft::new(&self.full_state(), self.seq)
    }

    /// Stores a change, and moves this room on once Postgres has it. Returns the doc's number with this change: the
    /// room may already have a later one, from another copy.
    async fn commit(
        &mut self,
        state: &AppState,
        doc_id: &str,
        mut tx: Transaction<'static, Postgres>,
        draft: Draft,
        author: &str,
        skip_conn: Option<u64>,
    ) -> ApiResult<i64> {
        sqlx::query(
            "insert into doc_updates (doc_id, seq, author_uuid, origin, update)
             select $1, r.seq, $2, r.origin, r.update from unnest($3::bigint[], $4::text[], $5::bytea[]) as r(seq, origin, update) order by r.seq",
        )
        .bind(doc_id)
        .bind(author)
        .bind(draft.rows.iter().map(|row| row.seq).collect::<Vec<_>>())
        .bind(draft.rows.iter().map(|row| row.origin.as_str()).collect::<Vec<_>>())
        .bind(draft.rows.iter().map(|row| row.update.as_slice()).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await
        .map_err(before_commit)?;
        let seq = draft.seq();
        for (seq, state) in &draft.checkpoints {
            sqlx::query("insert into doc_checkpoints (doc_id, seq, state) values ($1, $2, $3) on conflict do nothing")
                .bind(doc_id)
                .bind(seq)
                .bind(state)
                .execute(&mut *tx)
                .await
                .map_err(before_commit)?;
        }
        sqlx::query(
            "with due as (insert into doc_index_due (doc_id, due_at) values ($1, now() + make_interval(secs => $3)) on conflict (doc_id) do nothing)
             update docs set seq = $2, updated_at = now() where id = $1",
        )
        .bind(doc_id)
        .bind(seq)
        .bind(INDEX_AFTER.as_secs_f64())
        .execute(&mut *tx)
        .await
        .map_err(before_commit)?;
        let finite = draft.rows.iter().any(|row| row.origin != Origin::Live);
        if let Err(error) = tx.commit().await {
            tracing::warn!(doc = %doc_id, seq, %error, "a commit got no answer");
            self.find_out(state, doc_id, &draft).await?;
        } else {
            let owners = draft.claims.iter().map(|client| (*client, author.to_owned())).collect();
            self.advance(draft.rows.into_iter().map(|row| row.update).collect(), owners, seq, skip_conn)?;
        }
        state.rooms.shared.tell('s', doc_id);
        state.rooms.shared.index_soon();
        // Yjs already carries keystrokes. Ting wakes metadata/comment consumers
        // and announces finite API edits without creating a ting per keystroke.
        if finite {
            state.rooms.shared.hint(state, doc_id, "document");
        }
        Ok(seq)
    }

    /// The connection broke while Postgres was committing, so nobody knows whether it did. Taking the doc's row again
    /// waits until that transaction has ended, and then the list says it. Making the change again without knowing
    /// could write it twice.
    async fn find_out(&mut self, state: &AppState, doc_id: &str, draft: &Draft) -> ApiResult<()> {
        let Some(last) = draft.rows.last() else { return Ok(()) };
        for wait in 1..=12u64 {
            tokio::time::sleep(Duration::from_millis(100 * wait)).await;
            let mut tx = match self.begin(state, doc_id).await {
                Ok(tx) => tx,
                Err(e) if e.code == "not_found" => return Err(e),
                Err(_) => continue,
            };
            let stored: Result<Option<Vec<u8>>, _> = sqlx::query_scalar("select update from doc_updates where doc_id = $1 and seq = $2")
                .bind(doc_id)
                .bind(last.seq)
                .fetch_optional(&mut *tx)
                .await;
            match stored {
                Ok(Some(update)) if update == last.update => return Ok(()),
                Ok(_) => return Err(raced()),
                Err(_) => {}
            }
        }
        Err(ApiError::unavailable("The database stopped answering while your change was being saved.")
            .hint("Read the doc before you send the change again: it may be saved."))
    }

    /// Makes a Yjs client id this author's, unless it is someone else's already. The database decides: another copy may
    /// have given it to someone a moment ago.
    async fn claim_client(&self, db: &mut PgConnection, doc_id: &str, client: u64, author: &str) -> ApiResult<bool> {
        if let Some(owner) = self.clients.get(&client) {
            return Ok(owner == author);
        }
        let owner: String = sqlx::query_scalar(
            "insert into doc_clients (doc_id, client_id, author_uuid) values ($1, $2, $3)
             on conflict (doc_id, client_id) do update set author_uuid = doc_clients.author_uuid returning author_uuid",
        )
        .bind(doc_id)
        .bind(client as i64)
        .bind(author)
        .fetch_one(db)
        .await
        .map_err(before_commit)?;
        Ok(owner == author)
    }
}

/// Makes a change as `author`: `f` edits a copy of the doc (made from the live doc, or from the
/// doc as it was at `base_seq`), and what it changed is merged into the live doc. `f` runs again when
/// the change has to be made again; nothing of the first time is kept.
pub async fn edit<T>(
    state: &AppState,
    doc_id: &str,
    author: &str,
    origin: Origin,
    base_seq: Option<i64>,
    f: impl FnMut(&yrs::Doc) -> ApiResult<T>,
) -> ApiResult<(T, i64)> {
    edit_expecting(state, doc_id, author, origin, base_seq, None, f).await
}

/// Like [`edit`], but only when the doc is still at `expect_seq` (for changes computed from the
/// history outside the room); otherwise `Err` with code `conflict`, and the caller recomputes.
pub async fn edit_expecting<T>(
    state: &AppState,
    doc_id: &str,
    author: &str,
    origin: Origin,
    base_seq: Option<i64>,
    expect_seq: Option<i64>,
    mut f: impl FnMut(&yrs::Doc) -> ApiResult<T>,
) -> ApiResult<(T, i64)> {
    let mut tries = 0;
    let access = access_now(state, doc_id).await?;
    let (room, result, before) = loop {
        let room = state.rooms.open(state, doc_id).await?;
        let mut inner = room.inner.lock().await;
        let made = inner.edit(state, doc_id, author, origin, access, base_seq, expect_seq, &mut f).await;
        inner.flush(state).await;
        drop(inner);
        match made {
            Ok((result, before)) => break (room, result, before),
            Err(error) if once_more(&error, &mut tries).await => {}
            Err(error) => return Err(settled(error)),
        }
    };
    let (result, seq) = result;
    // Changes made through the API (a Silicon's edit, a restore) are searchable as soon as the call returns.
    if seq != before && let Err(e) = index(state, &room).await {
        tracing::warn!(doc = %doc_id, error = %e.message, "indexing failed");
    }
    Ok((result, seq))
}

/// What became of a whole new version written with [`write_version`].
pub struct Written {
    pub seq: i64,
    /// Where it met changes made since and couldn't merge cleanly, each with the id of the
    /// suggestion it became (none when the doc already read that way).
    pub conflicts: Vec<(write_doc::merge::Conflict, Option<String>)>,
}

/// A whole new version of the doc (`new`, as read from Markdown) written as `author` from the doc as
/// it was at `base_seq` (`PUT …/markdown`), merged with everything changed since
/// ([`write_doc::merge`], UNDERSTANDING.md "Never overwritten"): the clean part as one change (a
/// suggestion when `mode` says so), then each conflict as `author`'s suggestion on the doc as it
/// is, all under the room's lock so nothing comes in between. `check` sees the doc before and after
/// each change and can refuse it (a commenter may only add suggestions).
pub async fn write_version(
    state: &AppState,
    doc_id: &str,
    author: &str,
    base_seq: Option<i64>,
    new: &write_doc::Doc,
    mode: &ydoc::EditMode,
    check: impl Fn(&write_doc::Doc, &write_doc::Doc) -> ApiResult<()>,
) -> ApiResult<Written> {
    let mut tries = 0;
    let access = access_now(state, doc_id).await?;
    let (room, written, changed) = loop {
        let room = state.rooms.open(state, doc_id).await?;
        let mut inner = room.inner.lock().await;
        let made = inner.write_version(state, doc_id, author, access, base_seq, new, mode, &check).await;
        inner.flush(state).await;
        drop(inner);
        match made {
            Ok((written, changed)) => break (room, written, changed),
            Err(error) if once_more(&error, &mut tries).await => {}
            Err(error) => return Err(settled(error)),
        }
    };
    if changed && let Err(e) = index(state, &room).await {
        tracing::warn!(doc = %doc_id, error = %e.message, "indexing failed");
    }
    Ok(written)
}

/// A copy of the doc a change is made on, before what it changed is merged into the live doc.
struct Copy {
    /// The copy's own client id, which becomes the author's.
    client: u64,
    doc: yrs::Doc,
    before: StateVector,
    snapshot: yrs::Snapshot,
}

impl Copy {
    /// Deletions alone don't move the state vector, so this compares whole snapshots.
    fn changed(&self) -> bool {
        self.doc.transact().snapshot() != self.snapshot
    }
}

impl RoomState {
    /// One try of [`edit_expecting`]: what `f` gave with the doc's number after it, and the number before.
    #[allow(clippy::too_many_arguments)]
    async fn edit<T>(
        &mut self,
        state: &AppState,
        doc_id: &str,
        author: &str,
        origin: Origin,
        access: i64,
        base_seq: Option<i64>,
        expect_seq: Option<i64>,
        f: &mut impl FnMut(&yrs::Doc) -> ApiResult<T>,
    ) -> ApiResult<((T, i64), i64)> {
        self.loaded()?;
        let mut tx = self.begin(state, doc_id).await?;
        self.editable(access, expect_seq)?;
        if matches!(origin, Origin::Create | Origin::Import) || self.full_state().len() > LARGE {
            sqlx::query(MAY_TAKE_LONG).execute(&mut *tx).await.map_err(before_commit)?;
        }
        let before = self.seq;
        let copy = self.copy(&mut tx, doc_id, &self.ydoc, base_seq, &[]).await?;
        let result = f(&copy.doc)?;
        if !copy.changed() {
            return Ok(((result, before), before));
        }
        let mut draft = self.draft()?;
        self.take(&mut tx, doc_id, author, &copy, &mut draft, origin).await?;
        let seq = self.commit(state, doc_id, tx, draft, author, None).await?;
        Ok(((result, seq), before))
    }

    /// One try of [`write_version`], and whether it changed the doc.
    #[allow(clippy::too_many_arguments)]
    async fn write_version(
        &mut self,
        state: &AppState,
        doc_id: &str,
        author: &str,
        access: i64,
        base_seq: Option<i64>,
        new: &write_doc::Doc,
        mode: &ydoc::EditMode,
        check: &impl Fn(&write_doc::Doc, &write_doc::Doc) -> ApiResult<()>,
    ) -> ApiResult<(Written, bool)> {
        use write_doc::merge;
        let normal = |doc: &write_doc::Doc| write_doc::from_markdown(&write_doc::to_markdown(doc));
        self.loaded()?;
        let mut tx = self.begin(state, doc_id).await?;
        self.editable(access, None)?;
        sqlx::query(MAY_TAKE_LONG).execute(&mut *tx).await.map_err(before_commit)?;
        // The doc as it is, when it changed since the version the new one was written from.
        let theirs = base_seq
            .filter(|seq| *seq < self.seq)
            .map(|_| normal(&self.read()));

        let copy = self.copy(&mut tx, doc_id, &self.ydoc, base_seq, &[]).await?;
        let before = ydoc::read_doc(&copy.doc);
        let base = normal(&before);
        let plan = match &theirs {
            Some(theirs) => merge::plan(&base, theirs, new),
            None => merge::Plan {
                direct: new.clone(),
                conflicts: vec![],
            },
        };
        ydoc::with_txn(&copy.doc, |txn, frag| {
            ydoc::patch(txn, frag, &base, &plan.direct, mode)
        });
        check(&before, &ydoc::read_doc(&copy.doc))?;
        let mut draft = self.draft()?;
        if copy.changed() {
            let origin = if mode.suggest.is_some() {
                Origin::Suggestion
            } else {
                Origin::Edit
            };
            self.take(&mut tx, doc_id, author, &copy, &mut draft, origin).await?;
        }

        // Each conflict becomes a suggestion, made on its own copy of the doc as it is now.
        let mut conflicts = vec![];
        if let (Some(theirs), false) = (&theirs, plan.conflicts.is_empty()) {
            let now = normal(&ydoc::read_doc(&draft.doc));
            let mut copies: Vec<Copy> = vec![];
            for conflict in plan.conflicts {
                let taken: Vec<u64> = copies.iter().map(|c| c.client).chain(draft.claims.iter().copied()).collect();
                let copy = self.copy(&mut tx, doc_id, &draft.doc, None, &taken).await?;
                let current = ydoc::read_doc(&copy.doc);
                let id = ids::new_id("s");
                let target = merge::place(theirs, &now, &conflict);
                let suggest = ydoc::EditMode {
                    suggest: Some((id.clone(), author.to_owned())),
                };
                ydoc::with_txn(&copy.doc, |txn, frag| {
                    ydoc::patch(txn, frag, &now, &target, &suggest)
                });
                check(&current, &ydoc::read_doc(&copy.doc))?;
                let made = copy.changed();
                if made {
                    copies.push(copy);
                }
                conflicts.push((conflict, made.then_some(id)));
            }
            for copy in &copies {
                self.take(&mut tx, doc_id, author, copy, &mut draft, Origin::Suggestion).await?;
            }
        }
        let changed = !draft.rows.is_empty();
        let seq = if changed { self.commit(state, doc_id, tx, draft, author, None).await? } else { self.seq };
        Ok((Written { seq, conflicts }, changed))
    }

    /// Whether this room is still in use. Someone who waited for it can find that it was given up meanwhile.
    pub(crate) fn usable(&self) -> ApiResult<()> {
        if self.signals.stale.load(Ordering::Relaxed) {
            return Err(ApiError::unavailable("This doc is being reloaded.").hint("Try again in a moment."));
        }
        Ok(())
    }

    /// The same for a change, which is then made in the room that was loaded again.
    fn loaded(&self) -> ApiResult<()> {
        if self.signals.stale.load(Ordering::Relaxed) {
            // The next try gets a room that was loaded again.
            return Err(raced());
        }
        Ok(())
    }

    /// Refuses changes to a doc in the trash, one whose access changed since the author was allowed to change it
    /// (they may have waited here for long), or (with `expect_seq`) one that changed meanwhile.
    fn editable(&self, access: i64, expect_seq: Option<i64>) -> ApiResult<()> {
        if self.deleted {
            return Err(ApiError::conflict("This doc is in the trash.").hint("Restore it first."));
        }
        if access != self.access {
            return Err(ApiError::unavailable("This doc's sharing just changed.").hint("Send the change again."));
        }
        if expect_seq.is_some_and(|seq| seq != self.seq) {
            return Err(ApiError::conflict("The doc changed meanwhile."));
        }
        Ok(())
    }

    /// A copy of the doc as it is in `current` (or as it was at `base_seq`), with a client id no one has used
    /// here (nor one in `taken`).
    async fn copy(
        &self,
        db: &mut PgConnection,
        doc_id: &str,
        current: &yrs::Doc,
        base_seq: Option<i64>,
        taken: &[u64],
    ) -> ApiResult<Copy> {
        let client = loop {
            let candidate = ids::new_client_id();
            if !self.clients.contains_key(&candidate) && !taken.contains(&candidate) {
                break candidate;
            }
        };
        let doc = ydoc::new_ydoc(client);
        let base_state = match base_seq {
            Some(seq) if seq < self.seq => {
                let updates: Vec<Vec<u8>> = sqlx::query_scalar(
                    "select update from doc_updates where doc_id = $1 and seq <= $2 order by seq",
                )
                .bind(doc_id)
                .bind(seq)
                .fetch_all(db)
                .await
                .map_err(before_commit)?;
                let base = write_doc::history::replay(updates.iter().map(|u| u.as_slice()))?;
                base.transact()
                    .encode_state_as_update_v1(&StateVector::default())
            }
            _ => current
                .transact()
                .encode_state_as_update_v1(&StateVector::default()),
        };
        doc.transact_mut()
            .apply_update(Update::decode_v1(&base_state).map_err(ApiError::internal)?)
            .map_err(ApiError::internal)?;
        let (before, snapshot) = {
            let txn = doc.transact();
            (txn.state_vector(), txn.snapshot())
        };
        Ok(Copy {
            client,
            doc,
            before,
            snapshot,
        })
    }

    /// Merges what a copy changed into the draft, as `author`'s.
    async fn take(
        &self,
        db: &mut PgConnection,
        doc_id: &str,
        author: &str,
        copy: &Copy,
        draft: &mut Draft,
        origin: Origin,
    ) -> ApiResult<()> {
        // Two texts must never be written under one number, not even by the same account: only a new one will do.
        let new = sqlx::query("insert into doc_clients (doc_id, client_id, author_uuid) values ($1, $2, $3) on conflict do nothing")
            .bind(doc_id)
            .bind(copy.client as i64)
            .bind(author)
            .execute(db)
            .await
            .map_err(before_commit)?
            .rows_affected();
        if new != 1 {
            return Err(raced());
        }
        draft.claims.push(copy.client);
        draft.merge(&copy.doc.transact().encode_diff_v1(&copy.before), origin)
    }
}

/// Reads the live doc.
pub async fn read(state: &AppState, doc_id: &str) -> ApiResult<(write_doc::Doc, i64)> {
    let room = state.rooms.get(state, doc_id).await?;
    let inner = room.inner.lock().await;
    inner.usable()?;
    Ok((inner.read(), inner.seq))
}

/// Runs `f` with the live Yjs doc (read only).
pub async fn with_ydoc<T>(
    state: &AppState,
    doc_id: &str,
    f: impl FnOnce(&yrs::Doc, i64) -> T,
) -> ApiResult<T> {
    let room = state.rooms.get(state, doc_id).await?;
    let inner = room.inner.lock().await;
    inner.usable()?;
    Ok(f(&inner.ydoc, inner.seq))
}

/// The text of a doc as search knows it (the column `plain_text`). Postgres text can't hold NUL.
pub fn searched_text(doc: &write_doc::Doc) -> String {
    doc.without_suggestions().plain_text().replace('\0', "")
}

/// Updates the doc's search text, links and suggestions after it changed.
async fn index(state: &AppState, room: &Arc<Room>) -> ApiResult<()> {
    let (doc, seq) = {
        let inner = room.inner.lock().await;
        inner.usable()?;
        (inner.read(), inner.seq)
    };
    let plain = searched_text(&doc);
    let links: Vec<String> = doc
        .doc_links()
        .iter()
        .map(|l| l.replace('\0', "").trim().to_lowercase())
        .collect();
    // The uploaded images the doc shows: anyone who can open it can see them. Never forgotten, so an
    // older version still shows its images.
    let images: Vec<String> = write_doc::pandoc::images(&doc)
        .iter()
        .filter_map(|src| crate::content::asset_id_from_src(state, src))
        .collect();
    if !images.is_empty() {
        sqlx::query("insert into doc_assets (doc_id, asset_id) select $1, id from assets where id = any($2) on conflict do nothing")
            .bind(&room.doc_id)
            .bind(&images)
            .execute(&state.db)
            .await?;
    }
    let mut tx = state.db.begin().await?;
    // Never over a newer text that another copy was faster with.
    let stored: Option<i64> = sqlx::query_scalar(
        "update docs set plain_text = $2, links = $3, indexed_seq = $4,
            search = setweight(to_tsvector('simple', coalesce(title, '')), 'A') || setweight(to_tsvector('simple', $2), 'B')
         where id = $1 and indexed_seq <= $4 returning seq",
    )
    .bind(&room.doc_id)
    .bind(&plain)
    .bind(&links)
    .bind(seq)
    .fetch_optional(&mut *tx)
    .await?;
    // Changes lock the doc's row before they ask to be indexed, and this holds it: none can slip in between.
    if stored == Some(seq) {
        sqlx::query("delete from doc_index_due where doc_id = $1").bind(&room.doc_id).execute(&mut *tx).await?;
    } else if stored.is_some() {
        sqlx::query("update doc_index_due set due_at = now() + make_interval(secs => $2) where doc_id = $1")
            .bind(&room.doc_id)
            .bind(INDEX_AFTER.as_secs_f64())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    // New suggestions are announced to the doc's owner.
    for suggestion in doc.suggestions() {
        let inserted: Option<String> = sqlx::query_scalar(
            "insert into suggestions (doc_id, id, author_uuid) values ($1, $2, $3) on conflict do nothing returning id",
        )
        .bind(&room.doc_id)
        .bind(&suggestion.id)
        .bind(&suggestion.author)
        .fetch_optional(&state.db)
        .await?;
        if inserted.is_some() {
            crate::notify::suggestion_created(state, &room.doc_id, &suggestion, seq).await?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------
// Connections
// ------------------------------------------------------------------------------------------

/// What [`RoomState::enter`] needs to know about someone who opened a live connection.
struct Visitor {
    account: Option<Account>,
    caller: Option<crate::auth::Caller>,
    /// The version of the email gate their ticket passed.
    gate: i64,
}

pub async fn serve(
    state: AppState,
    doc_id: String,
    account: Option<Account>,
    mut caller: Option<crate::auth::Caller>,
    gate: i64,
    socket: WebSocket,
) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<WsMessage>();
    let mut writer = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            let closing = matches!(message, WsMessage::Close(_));
            if sink.send(message).await.is_err() || closing {
                break;
            }
        }
    });
    let conn_id = ids::new_client_id();
    let visitor = Visitor { account, caller: caller.clone(), gate };
    let (room, here) = match enter(&state, &doc_id, conn_id, &visitor, &tx).await {
        Ok(entered) => entered,
        Err(e) => {
            if e.code == "email_required" {
                let _ = tx.send(WsMessage::Binary(event_message(&json!({"type":"email_required"})).into()));
                let _ = tx.send(access_closed());
            } else if e.status.is_client_error() {
                let _ = tx.send(WsMessage::Binary(event_message(&json!({ "type": "role", "role": null })).into()));
                let _ = tx.send(access_closed());
            } else {
                let _ = tx.send(try_again());
            }
            goodbye(tx, writer, stream).await;
            return;
        }
    };

    // Not all at once when this copy stops, and not before requests stop coming here: whoever connects again
    // should reach another copy.
    let stopping = async {
        state.stopping.wait().await;
        tokio::time::sleep(some_ms(1000, 4000)).await;
    };
    tokio::pin!(stopping);
    let mut recheck = tokio::time::interval(Duration::from_secs(30));
    recheck.tick().await;
    let mut sign_of_life = tokio::time::interval(SIGN_OF_LIFE);
    sign_of_life.tick().await;
    let mut heard = Instant::now();
    let close = loop {
        let message = tokio::select! {
            msg = stream.next() => match msg { Some(Ok(msg)) => msg, _ => break None },
            // It was closed from here, or can't be reached.
            _ = &mut writer => {
                leave(&room, conn_id).await;
                let _ = tokio::time::timeout(Duration::from_secs(1), async { while let Some(Ok(_)) = stream.next().await {} }).await;
                return;
            }
            () = &mut stopping => break Some(restarting()),
            _ = sign_of_life.tick() => {
                if heard.elapsed() > GONE {
                    break None;
                }
                let _ = tx.send(WsMessage::Ping(Default::default()));
                let _ = tx.send(WsMessage::Binary(people::nothing().into()));
                continue;
            }
            _ = recheck.tick() => {
                let access = room.inner.lock().await.access;
                let allowed = async {
                    if let Some(c) = caller.as_mut() {
                        c.organizations = Default::default();
                        crate::auth::active(&state,&c.token,&c.uuid).await?;
                    }
                    crate::access::require_doc(&state,caller.as_ref(),&doc_id,Role::Viewer).await
                }.await;
                match allowed {
                    Ok((_,current)) => {
                        let mut inner = room.inner.lock().await;
                        // What waits was sorted by the roles from before.
                        inner.flush(&state).await;
                        // If access changed while this was asked, everyone's role was decided again, with the newer answer.
                        if inner.access == access && let Some(conn) = inner.conns.get_mut(&conn_id) && conn.role != current {
                            conn.role = current;
                            let _ = tx.send(WsMessage::Binary(event_message(&json!({"type":"role","role":current})).into()));
                        }
                    }
                    Err(_) => break None,
                }
                continue;
            }
        };
        heard = Instant::now();
        match message {
            WsMessage::Binary(bytes) => {
                // What arrived while the last change was being saved is saved together, each change still as its own
                // row. So behind a slow database or in a large doc, more and more of them don't have to wait.
                let mut size = bytes.len();
                let mut waiting = vec![bytes];
                let mut ended = false;
                while waiting.len() < TOGETHER && size < TOGETHER_BYTES {
                    match stream.next().now_or_never() {
                        None => break,
                        Some(Some(Ok(WsMessage::Binary(more)))) => {
                            size += more.len();
                            waiting.push(more);
                        }
                        Some(Some(Ok(WsMessage::Close(_)) | Err(_)) | None) => {
                            ended = true;
                            break;
                        }
                        Some(Some(Ok(_))) => {}
                    }
                }
                if let Err(e) = handle(&state, &room, conn_id, &waiting, &tx).await {
                    // Nothing after this may be answered: an answer says that everything before it is saved.
                    // The browser connects again and sends what isn't.
                    tracing::warn!(doc = %doc_id, error = %e.message, "a live message couldn't be handled");
                    break Some(try_again());
                }
                if ended {
                    break None;
                }
            }
            WsMessage::Close(_) => break None,
            _ => {}
        }
    };

    // Gone: tell the others its cursors left.
    leave(&room, conn_id).await;
    drop(room);
    if let Some(close) = close {
        let _ = tx.send(close);
    }
    goodbye(tx, writer, stream).await;
    drop(here);
}

async fn leave(room: &Arc<Room>, conn_id: u64) {
    room.inner.lock().await.remove_connection(conn_id);
}

/// Lets what is still to be sent reach the other side, for a moment. What it says meanwhile is read and dropped: a
/// socket that closes with something unread loses its last words.
async fn goodbye(tx: mpsc::UnboundedSender<WsMessage>, mut writer: tokio::task::JoinHandle<()>, mut stream: futures::stream::SplitStream<WebSocket>) {
    drop(tx);
    let said = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = (&mut writer).await;
        while let Some(Ok(_)) = stream.next().await {}
    })
    .await;
    if said.is_err() {
        writer.abort();
    }
}

/// Adds a connection to the doc's room, as what its person may do right now.
async fn enter(
    state: &AppState,
    doc_id: &str,
    conn_id: u64,
    visitor: &Visitor,
    tx: &mpsc::UnboundedSender<WsMessage>,
) -> ApiResult<(Arc<Room>, Here)> {
    let mut tries = 0;
    loop {
        let room = state.rooms.open(state, doc_id).await?;
        // From here on this copy follows the doc.
        let here = Here::new(state, &room);
        let entered = room.inner.lock().await.enter(state, doc_id, conn_id, visitor, tx).await;
        match entered {
            Ok(()) => return Ok((room, here)),
            Err(error) if once_more(&error, &mut tries).await => {}
            Err(error) => return Err(settled(error)),
        }
    }
}

impl RoomState {
    async fn enter(
        &mut self,
        state: &AppState,
        doc_id: &str,
        conn_id: u64,
        visitor: &Visitor,
        tx: &mpsc::UnboundedSender<WsMessage>,
    ) -> ApiResult<()> {
        self.loaded()?;
        self.catch_up(state, doc_id).await?;
        // Asked after the room's numbers: if access changes from now on, they say so, and everyone here is checked
        // again.
        let doc = crate::access::load_doc(state, doc_id).await?;
        let role = crate::access::doc_role(state, visitor.caller.as_ref(), &doc)
            .await?
            .ok_or_else(|| ApiError::not_found("This doc"))?;
        if doc.require_email && doc.public_access != "none" && doc.email_gate_version != visitor.gate {
            return Err(crate::visitors::required());
        }
        // Hello: start syncing, then who wrote what, then who's here.
        let sv = self.ydoc.transact().state_vector();
        let _ = tx.send(WsMessage::Binary(
            encode(&Message::Sync(SyncMessage::SyncStep1(sv))).into(),
        ));
        match self.authors_event(state).await {
            Ok(bytes) => {
                let _ = tx.send(WsMessage::Binary(bytes.into()));
            }
            // They come before the next update.
            Err(_) => self.authors_due = true,
        }
        let _ = tx.send(WsMessage::Binary(
            event_message(&json!({ "type": "hello", "role": role.as_str(), "account": visitor.account, "seq": self.seq })).into(),
        ));
        let _ = tx.send(WsMessage::Binary(self.everyones_awareness().into()));
        self.connect(
            conn_id,
            Conn {
                tx: tx.clone(),
                account: visitor.account.clone(),
                caller: visitor.caller.clone(),
                role,
                awareness: HashSet::new(),
            },
        );
        Ok(())
    }
}

async fn handle(state: &AppState, room: &Arc<Room>, conn_id: u64, waiting: &[Bytes], tx: &mpsc::UnboundedSender<WsMessage>) -> ApiResult<()> {
    let messages: Vec<Message> = waiting
        .iter()
        .flat_map(|bytes| {
            let mut decoder = DecoderV1::new(Cursor::new(bytes.as_ref()));
            MessageReader::new(&mut decoder).filter_map(Result::ok).collect::<Vec<_>>()
        })
        .collect();
    let (mut updates, mut announced) = (vec![], vec![]);
    for message in messages {
        match message {
            Message::Sync(SyncMessage::SyncStep2(update)) | Message::Sync(SyncMessage::Update(update)) => updates.push(update),
            Message::Awareness(update) => announced.push(update),
            Message::Sync(SyncMessage::SyncStep1(sv)) => {
                // The answer says that everything before the question is saved.
                take_in(state, room, conn_id, &mut updates, &mut announced, tx).await?;
                let inner = room.inner.lock().await;
                // The history (the text of everything deleted) is for editors, like versions: anyone else
                // syncs from a copy without it.
                let reader = inner
                    .conns
                    .get(&conn_id)
                    .is_some_and(|c| c.role < Role::Editor);
                let update = if reader {
                    match write_doc::history::without_history(&inner.full_state()) {
                        Ok(doc) => doc.transact().encode_state_as_update_v1(&sv),
                        Err(e) => {
                            tracing::warn!(doc = %room.doc_id, error = %e, "couldn't make a copy without the history");
                            continue;
                        }
                    }
                } else {
                    inner.ydoc.transact().encode_state_as_update_v1(&sv)
                };
                if let Some(conn) = inner.conns.get(&conn_id) {
                    let _ = conn.tx.send(WsMessage::Binary(
                        encode(&Message::Sync(SyncMessage::SyncStep2(update))).into(),
                    ));
                }
            }
            Message::AwarenessQuery => {
                take_in(state, room, conn_id, &mut updates, &mut announced, tx).await?;
                let inner = room.inner.lock().await;
                if let Some(conn) = inner.conns.get(&conn_id) {
                    let _ = conn.tx.send(WsMessage::Binary(inner.everyones_awareness().into()));
                }
            }
            _ => {}
        }
    }
    take_in(state, room, conn_id, &mut updates, &mut announced, tx).await
}

/// Saves the changes that came until now together, and then shows where their author is. A refused change is told to the
/// browser; an error is only what may go well the next time.
async fn take_in(
    state: &AppState,
    room: &Arc<Room>,
    conn_id: u64,
    updates: &mut Vec<Vec<u8>>,
    announced: &mut Vec<AwarenessUpdate>,
    tx: &mpsc::UnboundedSender<WsMessage>,
) -> ApiResult<()> {
    let updates = std::mem::take(updates);
    let mut refused = vec![];
    if !updates.is_empty() {
        match apply_client_updates(state, room, conn_id, &updates).await {
            Ok(()) => {}
            Err(error) if error.status.is_server_error() => return Err(error),
            Err(error) if updates.len() == 1 => refused.push(error),
            // One of them can't be accepted, but the others can. Or they have to come one at a time anyway.
            Err(_) => {
                for update in &updates {
                    match apply_client_updates(state, room, conn_id, std::slice::from_ref(update)).await {
                        Ok(()) => {}
                        Err(error) if error.status.is_server_error() => return Err(error),
                        Err(error) => refused.push(error),
                    }
                }
            }
        }
    }
    for error in refused {
        tracing::warn!(doc = %room.doc_id, error = %error.message, "live message refused");
        let _ = tx.send(WsMessage::Binary(event_message(&json!({ "type": "rejected", "reason": error.message })).into()));
    }
    let announced = std::mem::take(announced);
    if !announced.is_empty() {
        let mut inner = room.inner.lock().await;
        for update in announced {
            inner.announced(conn_id, update);
        }
    }
    Ok(())
}

async fn apply_client_updates(state: &AppState, room: &Arc<Room>, conn_id: u64, updates: &[Vec<u8>]) -> ApiResult<()> {
    let mut tries = 0;
    loop {
        let mut inner = room.inner.lock().await;
        let stored = inner.client_updates(state, &room.doc_id, conn_id, updates).await;
        inner.flush(state).await;
        drop(inner);
        match stored {
            Err(error) if once_more(&error, &mut tries).await => {}
            Err(error) => return Err(settled(error)),
            Ok(()) => return Ok(()),
        }
    }
}

/// What an update has that a doc hasn't: the Yjs clients who inserted something, and whether anything is deleted.
fn news(doc: &yrs::Doc, update: &Update) -> (Vec<u64>, bool) {
    let snapshot = doc.transact().snapshot();
    let clients = write_doc::history::inserted_upper(update)
        .into_iter()
        .filter(|(client, end)| *end > snapshot.state_map.get(&yrs::ClientID::new(*client)))
        .map(|(client, _)| client)
        .collect();
    (clients, !update.delete_set().diff(&snapshot.delete_set).is_empty())
}

impl RoomState {
    async fn client_updates(&mut self, state: &AppState, doc_id: &str, conn_id: u64, updates: &[Vec<u8>]) -> ApiResult<()> {
        self.usable()?;
        if !self.conns.contains_key(&conn_id) {
            return Ok(());
        }
        let read = updates
            .iter()
            .map(|bytes| Update::decode_v1(bytes).map_err(|_| ApiError::invalid("That change couldn't be read.")))
            .collect::<ApiResult<Vec<Update>>>()?;
        // What this room has is stored, so nothing new here means nothing to store.
        if read.iter().all(|update| news(&self.ydoc, update) == (vec![], false)) {
            return Ok(());
        }
        // Together, only the doc before and after all of them is checked. That is enough for an editor. Of a commenter,
        // every single change must be a suggestion, because every one is a version of the doc.
        let alone = |role: Role| match role < Role::Editor && read.len() > 1 {
            true => Err(ApiError::conflict("These changes are saved one at a time.")),
            false => Ok(()),
        };
        alone(self.conns.get(&conn_id).map_or(Role::Editor, |c| c.role))?;
        let mut tx = self.begin(state, doc_id).await?;
        // From here on the room is what is stored, and the roles are the ones that count now.
        let (role, account) = match self.conns.get(&conn_id) {
            Some(c) => (c.role, c.account.clone()),
            None => return Ok(()),
        };
        alone(role)?;
        let (mut new_clients, mut deletes) = (vec![], false);
        for update in &read {
            let (clients, more) = news(&self.ydoc, update);
            new_clients.extend(clients);
            deletes |= more;
        }
        new_clients.sort_unstable();
        new_clients.dedup();
        if new_clients.is_empty() && !deletes {
            return Ok(());
        }
        let Some(account) = account else {
            return Err(ApiError::forbidden("Sign in to change this doc."));
        };
        if role < Role::Commenter || self.deleted {
            return Err(ApiError::forbidden("You can't change this doc."));
        }
        let forged = || ApiError::forbidden("That change claims to come from someone else.");
        if new_clients.iter().any(|client| self.clients.get(client).is_some_and(|owner| *owner != account.uuid)) {
            return Err(forged());
        }
        // Reject clock gaps before Yrs can integrate a Skip which Yjs cannot replay. Missing
        // dependencies are refused on a scratch document, never left pending in the live room.
        {
            let known = self.ydoc.transact().state_vector();
            let mut reached = HashMap::new();
            for update in &read {
                for (client, ranges) in update.insertions(true).iter() {
                    let next = reached.entry(*client).or_insert_with(|| known.get(client));
                    for range in ranges.iter() {
                        if range.start > *next {
                            return Err(ApiError::conflict(
                                "An earlier change is missing. Reconnect to sync your changes first.",
                            ));
                        }
                        *next = (*next).max(range.end);
                    }
                }
            }
        }
        let before = self.read();
        let mut draft = self.draft()?;
        for update in updates {
            draft.merge(update, Origin::Live)?;
        }
        if draft.doc.transact().has_missing_updates() {
            return Err(ApiError::conflict(
                "An earlier change is missing. Reconnect to sync your changes first.",
            ));
        }
        validation::validate(&draft.doc)?;
        if validation::new_code_marks(&self.ydoc, &draft.doc) {
            return Err(ApiError::invalid(
                "Code suggestions must be made on the code block.",
            ));
        }
        let after = ydoc::read_doc(&draft.doc);
        if role == Role::Commenter
            && (!suggestion_only(&before, &after, &account.uuid)
                || validation::unmodeled_changes(&self.ydoc, &draft.doc, &account.uuid))
        {
            return Err(ApiError::forbidden("Commenters can only suggest changes.")
                .hint("Switch to suggesting."));
        }
        if suggests_for_someone_else(&before, &after, &account.uuid)
            || validation::foreign_suggestions(&self.ydoc, &draft.doc, &account.uuid)
        {
            return Err(ApiError::forbidden(
                "A suggestion can only be made in your own name.",
            ));
        }
        for client in new_clients {
            if !self.claim_client(&mut tx, doc_id, client, &account.uuid).await? {
                return Err(forged());
            }
            if !self.clients.contains_key(&client) {
                draft.claims.push(client);
            }
        }
        if draft.rows.is_empty() {
            return Ok(());
        }
        self.commit(state, doc_id, tx, draft, &account.uuid, Some(conn_id)).await?;
        Ok(())
    }
}

/// Whether `after` has a new suggestion that names someone other than `author` as its author.
/// (Typing inside someone's pending suggestion adds to theirs, which is fine.)
pub fn suggests_for_someone_else(
    before: &write_doc::Doc,
    after: &write_doc::Doc,
    author: &str,
) -> bool {
    let known: std::collections::HashSet<(String, String)> = before
        .suggestions()
        .into_iter()
        .map(|s| (s.id, s.author))
        .collect();
    after
        .suggestions()
        .into_iter()
        .any(|s| s.author != author && !known.contains(&(s.id, s.author)))
}

/// Whether `after` differs from `before` only by `author`'s own suggestions.
pub fn suggestion_only(before: &write_doc::Doc, after: &write_doc::Doc, author: &str) -> bool {
    if before.without_suggestions() != after.without_suggestions() {
        return false;
    }
    let others = |doc: &write_doc::Doc| -> Vec<write_doc::SuggestionSummary> {
        doc.suggestions()
            .into_iter()
            .filter(|s| s.author != author)
            .collect()
    };
    others(before) == others(after)
}
