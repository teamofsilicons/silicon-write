//! What the copies of the service tell each other, and the timed work they share.
//!
//! After a commit a copy sends a `NOTIFY` with numbers and ids only, never text. It is a hint to look, not the news
//! itself: what happened is in the tables, and every copy also compares the numbers of all docs it has open every few
//! seconds, with one query. So a hint that gets lost costs a moment and no text.
//!
//! Each copy keeps one connection for `LISTEN`, besides the ones in its pool.
//!
//! A copy nobody is connected to does nothing here except wait, and look once a minute for work that a stopped copy
//! left behind.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use sqlx::postgres::{PgListener, PgPoolOptions};
use tokio::sync::Notify;

use super::{Room, now_ms, people, some_ms};
use crate::error::ApiResult;
use crate::ids;
use crate::state::AppState;

const CHANNEL: &str = "write_live";
/// How often the numbers of all open docs are compared.
const COMPARE: Duration = Duration::from_secs(3);
/// How often a copy with people says that it is alive.
const SIGN_OF_LIFE: Duration = Duration::from_secs(9);
/// What a copy wrote about its people counts for this long after its last sign of life.
pub const ALIVE_SECONDS: f64 = 30.0;
/// Nothing was heard for this long, not even what this copy sent itself: the listening connection is made anew.
const DEAF: Duration = Duration::from_secs(20);
/// How often to look for what others left behind.
const LEFTOVERS: Duration = Duration::from_secs(60);
/// Whoever indexes a doc has this long before another copy does it.
const INDEX_LEASE_SECONDS: f64 = 30.0;

pub struct Shared {
    /// This copy's name among the others. A new one at every start.
    pub copy: String,
    /// What to tell the others: for each doc, letters for what changed.
    out: Mutex<HashMap<String, BTreeSet<char>>>,
    telling: Notify,
    /// Connections and event streams on this copy, in all docs.
    people: Arc<AtomicUsize>,
    came: Notify,
    index: Notify,
    /// When something was last heard over the listening connection, and when this copy last gave a sign of life.
    heard: AtomicU64,
    lived: AtomicU64,
    listen_again: Notify,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            copy: ids::new_id("w"),
            out: Default::default(),
            telling: Notify::new(),
            people: Default::default(),
            came: Notify::new(),
            index: Notify::new(),
            heard: AtomicU64::new(0),
            lived: AtomicU64::new(0),
            listen_again: Notify::new(),
        }
    }
}

/// Someone who needs this copy to follow the others, for as long as this exists.
pub struct Person(Arc<AtomicUsize>);

impl Drop for Person {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Shared {
    pub fn person(&self) -> Person {
        if self.people.fetch_add(1, Ordering::Relaxed) == 0 {
            self.came.notify_one();
        }
        Person(self.people.clone())
    }

    fn deserted(&self) -> bool {
        self.people.load(Ordering::Relaxed) == 0
    }

    /// Tells the other copies to look at a doc: `s` its text, `e` its other events, `a` who may open it, `t` someone's
    /// read marks, `p` who is there. Goes out in a moment, together with whatever else there is.
    pub fn tell(&self, what: char, doc_id: &str) {
        self.out.lock().unwrap().entry(doc_id.to_owned()).or_default().insert(what);
        self.telling.notify_one();
    }

    /// A doc changed in a way that open pages elsewhere want to hear of through Ting, on whichever copy they are.
    pub fn hint(&self, state: &AppState, doc_id: &str, change: &str) {
        if state.config.ting_url.is_none() {
            return;
        }
        if let Some((letter, _)) = HINTS.iter().find(|(_, name)| *name == change) {
            state.rooms.notifications.changed(doc_id, change);
            self.tell(*letter, doc_id);
        }
    }

    /// A change was stored that search doesn't know yet.
    pub fn index_soon(&self) {
        self.index.notify_one();
    }

    /// Says that this copy is alive, unless it just did. What it writes about its people counts only then.
    pub async fn sign_of_life(&self, state: &AppState) -> sqlx::Result<()> {
        if now_ms().saturating_sub(self.lived.load(Ordering::Relaxed)) < SIGN_OF_LIFE.as_millis() as u64 {
            return Ok(());
        }
        let known = sqlx::query("update live_copies set seen_at = now() where copy = $1 and seen_at > now() - make_interval(secs => $2)")
            .bind(&self.copy)
            .bind(ALIVE_SECONDS)
            .execute(&state.db)
            .await?
            .rows_affected()
            == 1;
        if !known {
            // The first sign of life, or the first after others stopped believing in this copy. They may have
            // deleted what it wrote.
            sqlx::query("insert into live_copies (copy) values ($1) on conflict (copy) do update set seen_at = now()")
                .bind(&self.copy)
                .execute(&state.db)
                .await?;
            for room in state.rooms.all() {
                if let Ok(mut inner) = room.inner.try_lock() {
                    inner.publish_all = true;
                }
                room.signals.publish.notify_one();
            }
        }
        self.lived.store(now_ms(), Ordering::Relaxed);
        Ok(())
    }
}

/// Hints for Ting, as letters.
const HINTS: [(char, &str); 3] = [('D', "document"), ('M', "meta"), ('T', "threads")];

/// One message: who sent it, what changed, in which doc.
fn payload(copy: &str, what: &BTreeSet<char>, doc_id: &str) -> String {
    format!("{copy} {} {doc_id}", what.iter().collect::<String>())
}

fn parse(payload: &str) -> Option<(&str, &str, &str)> {
    let mut parts = payload.splitn(3, ' ');
    Some((parts.next()?, parts.next()?, parts.next()?))
}

/// Starts the work that goes on for as long as this copy runs.
pub fn start(state: &AppState) {
    tokio::spawn(listen(state.clone()));
    tokio::spawn(tell(state.clone()));
    tokio::spawn(compare(state.clone()));
    tokio::spawn(index(state.clone()));
    tokio::spawn(tidy(state.clone()));
}

/// Follows what other copies do with one doc, for as long as its room is in memory.
pub(super) fn follow(state: &AppState, room: &Arc<Room>) {
    let signals = room.signals.clone();
    {
        let (state, signals, weak) = (state.clone(), signals.clone(), Arc::downgrade(room));
        tokio::spawn(async move {
            loop {
                signals.behind.notified().await;
                let Some(room) = weak.upgrade().filter(|room| !room.stale()) else { return };
                if signals.marks.swap(false, Ordering::Relaxed) {
                    room.inner.lock().await.threads_changed();
                }
                if room.deserted() {
                    continue;
                }
                let done = room.inner.lock().await.catch_up(&state, &room.doc_id).await;
                if let Err(e) = done
                    && !room.stale()
                {
                    tracing::warn!(doc = %room.doc_id, error = %e.message, "couldn't follow a doc");
                    drop(room);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    signals.behind.notify_one();
                }
            }
        });
    }
    {
        let (state, signals, weak) = (state.clone(), signals.clone(), Arc::downgrade(room));
        tokio::spawn(async move {
            loop {
                signals.publish.notified().await;
                tokio::time::sleep(people::pause()).await;
                // A stale room's people have left as well: the table has to say so.
                let Some(room) = weak.upgrade() else { return };
                if let Err(error) = people::publish(&state, &room).await {
                    tracing::warn!(doc = %room.doc_id, %error, "couldn't tell the other copies who is here");
                    drop(room);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    signals.publish.notify_one();
                }
            }
        });
    }
    let (state, weak) = (state.clone(), Arc::downgrade(room));
    tokio::spawn(async move {
        loop {
            signals.look.notified().await;
            let Some(room) = weak.upgrade().filter(|room| !room.stale()) else { return };
            if room.deserted() {
                continue;
            }
            if let Err(e) = people::look(&state, &room).await {
                tracing::warn!(doc = %room.doc_id, error = %e.message, "couldn't read who is on the other copies");
                drop(room);
                tokio::time::sleep(Duration::from_secs(1)).await;
                signals.look.notify_one();
            }
        }
    });
}

/// Hears what the other copies say.
async fn listen(state: AppState) {
    let shared = &state.rooms.shared;
    let mut wait = Duration::from_millis(200);
    loop {
        let result = async {
            // Its own connection: one that only listens would be missing from the pool for good.
            let pool = PgPoolOptions::new().max_connections(1).idle_timeout(None).max_lifetime(None).connect_lazy_with((*state.db.connect_options()).clone());
            let mut listener = PgListener::connect_with(&pool).await?;
            listener.listen(CHANNEL).await?;
            shared.heard.store(now_ms(), Ordering::Relaxed);
            wait = Duration::from_millis(200);
            let _ = shared.listen_again.notified().now_or_never();
            // Whatever was said before went unheard.
            look_around(&state);
            loop {
                tokio::select! {
                    heard = listener.try_recv() => {
                        shared.heard.store(now_ms(), Ordering::Relaxed);
                        match heard? {
                            Some(message) => hear(&state, message.payload()),
                            // The connection was lost and is there again.
                            None => look_around(&state),
                        }
                    }
                    () = shared.listen_again.notified() => {
                        tracing::warn!("the listening connection went silent; making a new one");
                        return Ok::<_, sqlx::Error>(());
                    }
                }
            }
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "not listening to the other copies; trying again");
        }
        tokio::time::sleep(wait + some_ms(0, 100)).await;
        wait = (wait * 2).min(Duration::from_secs(5));
    }
}

fn hear(state: &AppState, message: &str) {
    let Some((copy, what, doc_id)) = parse(message) else { return };
    if copy == state.rooms.shared.copy {
        return;
    }
    for letter in what.chars() {
        if let Some((_, change)) = HINTS.iter().find(|(l, _)| *l == letter) {
            state.rooms.notifications.changed(doc_id, change);
        }
    }
    if what.contains('x') {
        // A copy stopped: its search work is anybody's now.
        state.rooms.shared.index_soon();
    }
    let Some(room) = state.rooms.opened(doc_id) else { return };
    if what.contains('t') {
        room.signals.marks.store(true, Ordering::Relaxed);
    }
    if what.contains(['s', 'e', 'a', 't']) {
        room.signals.behind.notify_one();
    }
    if what.contains('p') {
        room.signals.look.notify_one();
    }
}

/// Every open doc looks for itself what happened.
fn look_around(state: &AppState) {
    for room in state.rooms.all() {
        room.signals.behind.notify_one();
        room.signals.look.notify_one();
    }
}

async fn tell(state: AppState) {
    loop {
        state.rooms.shared.telling.notified().await;
        if let Err(error) = tell_now(&state).await {
            tracing::warn!(%error, "couldn't tell the other copies; trying again");
            tokio::time::sleep(Duration::from_millis(500)).await;
            state.rooms.shared.telling.notify_one();
        }
    }
}

async fn tell_now(state: &AppState) -> sqlx::Result<()> {
    let shared = &state.rooms.shared;
    let news = std::mem::take(&mut *shared.out.lock().unwrap());
    if news.is_empty() {
        return Ok(());
    }
    let payloads: Vec<String> = news.iter().map(|(doc_id, what)| payload(&shared.copy, what, doc_id)).collect();
    let sent = sqlx::query("select pg_notify($1, message) from unnest($2::text[]) as message").bind(CHANNEL).bind(&payloads).execute(&state.db).await;
    if sent.is_err() {
        let mut out = shared.out.lock().unwrap();
        for (doc_id, what) in news {
            out.entry(doc_id).or_default().extend(what);
        }
    }
    sent.map(|_| ())
}

/// The net under the hints: compares the numbers of all docs that people have open here, and notices copies that died.
async fn compare(state: AppState) {
    let shared = &state.rooms.shared;
    let mut alive: HashSet<String> = HashSet::new();
    loop {
        if shared.deserted() {
            shared.came.notified().await;
            // Nobody has listened for an answer until now.
            shared.heard.store(now_ms(), Ordering::Relaxed);
            shared.tell('.', "");
        }
        if let Err(error) = compare_once(&state, &mut alive).await {
            tracing::warn!(%error, "couldn't compare the open docs with what is stored");
        }
        let silence = now_ms().saturating_sub(shared.heard.load(Ordering::Relaxed));
        if silence > DEAF.as_millis() as u64 {
            shared.heard.store(now_ms(), Ordering::Relaxed);
            shared.listen_again.notify_one();
        } else if silence > DEAF.as_millis() as u64 / 2 {
            shared.tell('.', "");
        }
        tokio::time::sleep(COMPARE).await;
    }
}

async fn compare_once(state: &AppState, alive: &mut HashSet<String>) -> sqlx::Result<()> {
    let shared = &state.rooms.shared;
    shared.sign_of_life(state).await?;
    let now: HashSet<String> = sqlx::query_scalar("select copy from live_copies where seen_at > now() - make_interval(secs => $1)")
        .bind(ALIVE_SECONDS)
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .collect();
    let rooms: HashMap<String, Arc<Room>> =
        state.rooms.all().into_iter().filter(|room| !room.deserted() && !room.stale()).map(|room| (room.doc_id.clone(), room)).collect();
    if now != *alive {
        for room in rooms.values() {
            room.signals.look.notify_one();
        }
        if alive.iter().any(|copy| !now.contains(copy)) {
            shared.index_soon();
        }
        *alive = now;
    }
    if rooms.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = rooms.keys().map(String::as_str).collect();
    let stored: Vec<(String, i64, i64, i64, i64)> =
        sqlx::query_as("select id, seq, event_seq, access_version, email_gate_version from docs where id = any($1)").bind(&ids).fetch_all(&state.db).await?;
    let stored: HashMap<String, (i64, i64, i64, i64)> = stored.into_iter().map(|(id, seq, events, access, gate)| (id, (seq, events, access, gate))).collect();
    for (id, room) in &rooms {
        // One that is busy right now looks at the numbers anyway; looking once more costs little.
        let same = room.inner.try_lock().is_ok_and(|inner| inner.all_sent() && stored.get(id) == Some(&(inner.seq, inner.event_seq, inner.access, inner.gate)));
        if !same {
            room.signals.behind.notify_one();
        }
    }
    Ok(())
}

/// Brings search up to date a moment after a doc changed. The list of docs is in Postgres, so what a stopped copy
/// didn't get to is done by another one.
async fn index(state: AppState) {
    let mut wait = Duration::ZERO;
    loop {
        // Someone types on for a while: once every moment is enough.
        let woken = tokio::time::timeout(wait, state.rooms.shared.index.notified()).await.is_ok();
        if woken {
            tokio::time::sleep(super::INDEX_AFTER).await;
        }
        if state.stopping.begun() {
            return;
        }
        wait = match index_due(&state, !woken).await {
            Ok(Some(next)) => next.clamp(Duration::from_millis(100), LEFTOVERS),
            Ok(None) => LEFTOVERS,
            Err(e) => {
                tracing::warn!(error = %e.message, "couldn't bring search up to date");
                Duration::from_secs(5)
            }
        };
    }
}

/// Indexes what is due, and says when the next doc will be. With `leftovers` it also looks for docs that aren't in the
/// list: a copy of the version before this one writes nothing there, and leaves only two numbers that differ.
async fn index_due(state: &AppState, leftovers: bool) -> ApiResult<Option<Duration>> {
    if leftovers {
        sqlx::query("insert into doc_index_due (doc_id, due_at) select id, now() from docs where seq > indexed_seq on conflict do nothing").execute(&state.db).await?;
    }
    loop {
        let doc: Option<String> = sqlx::query_scalar(
            "update doc_index_due set due_at = now() + make_interval(secs => $1)
              where doc_id = (select doc_id from doc_index_due where due_at <= now() order by due_at limit 1 for update skip locked)
             returning doc_id",
        )
        .bind(INDEX_LEASE_SECONDS)
        .fetch_optional(&state.db)
        .await?;
        let Some(doc) = doc else { break };
        let done = match state.rooms.get(state, &doc).await {
            Ok(room) => super::index(state, &room).await,
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            tracing::warn!(doc = %doc, error = %e.message, "indexing failed");
        }
        if state.stopping.begun() {
            return Ok(None);
        }
    }
    let next: Option<f64> = sqlx::query_scalar("select extract(epoch from min(due_at) - now())::float8 from doc_index_due").fetch_one(&state.db).await?;
    Ok(next.map(|seconds| Duration::from_secs_f64(seconds.max(0.0))))
}

/// Throws away what nobody can use any more, once a minute, on one copy at a time.
async fn tidy(state: AppState) {
    loop {
        tokio::time::sleep(LEFTOVERS + some_ms(0, 10_000)).await;
        if state.stopping.begun() {
            return;
        }
        state.rooms.forget_idle();
        if let Err(error) = tidy_once(&state).await {
            tracing::warn!(%error, "couldn't delete expired rows");
        }
    }
}

async fn tidy_once(state: &AppState) -> sqlx::Result<()> {
    let mut tx = state.db.begin().await?;
    let mine: bool = sqlx::query_scalar("select pg_try_advisory_xact_lock(hashtextextended('silicon-write live tidy', 0))").fetch_one(&mut *tx).await?;
    if !mine {
        return Ok(());
    }
    sqlx::query("delete from live_tickets where expires_at < now()").execute(&mut *tx).await?;
    // A copy that was only cut off for a while writes everything again when it is back.
    for table in ["live_presence", "ting_receivers"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from {table} t where not exists (select 1 from live_copies c where c.copy = t.copy and c.seen_at > now() - make_interval(secs => $1))"
        )))
        .bind(2.0 * ALIVE_SECONDS)
        .execute(&mut *tx)
        .await?;
    }
    // The rows stay, so that a late request can't bring them back, but without who asked.
    sqlx::query("update ting_watches set caller = null, expires_at = null where expires_at < now()").execute(&mut *tx).await?;
    sqlx::query("delete from live_copies where seen_at < now() - interval '1 hour'").execute(&mut *tx).await?;
    // Newer ones are kept by number. A cursor from before that starts again with the whole doc.
    sqlx::query("delete from doc_events where at < now() - interval '30 days'").execute(&mut *tx).await?;
    tx.commit().await
}

/// The last thing a stopping copy does, once its connections were told to go elsewhere: nobody it had is shown as
/// present any longer, and nothing it still had to say is lost.
pub async fn leave(state: &AppState) {
    let shared = &state.rooms.shared;
    for _ in 0..25 {
        if shared.deserted() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let gone = async {
        let docs: Vec<String> = sqlx::query_scalar(
            "with me as (delete from live_copies where copy = $1), them as (delete from live_presence where copy = $1 returning doc_id), hints as (delete from ting_receivers where copy = $1)
             select distinct doc_id from them",
        )
        .bind(&shared.copy)
        .fetch_all(&state.db)
        .await?;
        for doc in docs {
            shared.tell('p', &doc);
        }
        shared.tell('x', "");
        tell_now(state).await
    };
    // A pod is killed after 30 seconds, and `stopping::AT_MOST` may be over already.
    match tokio::time::timeout(Duration::from_secs(2), gone).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "couldn't tell the other copies that this one is stopping"),
        Err(_) => tracing::warn!("the database didn't answer while stopping"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_has_ids_and_letters_only() {
        let message = payload("w_one", &BTreeSet::from(['s', 'e']), "d_doc");
        assert_eq!(message, "w_one es d_doc");
        assert_eq!(parse(&message), Some(("w_one", "es", "d_doc")));
        assert_eq!(parse(&payload("w_one", &BTreeSet::from(['.']), "")), Some(("w_one", ".", "")));
        assert_eq!(parse("anything"), None);
        // Postgres takes 8000 bytes.
        assert!(message.len() < 200);
    }

    #[test]
    fn what_is_said_about_a_doc_goes_out_together() {
        let shared = Shared::default();
        for what in ['s', 'p', 's'] {
            shared.tell(what, "d_doc");
        }
        shared.tell('a', "d_other");
        let out = shared.out.lock().unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out["d_doc"], BTreeSet::from(['p', 's']));
    }

    #[test]
    fn a_copy_is_deserted_again_when_the_last_one_leaves() {
        let shared = Shared::default();
        assert!(shared.deserted());
        let (one, two) = (shared.person(), shared.person());
        drop(one);
        assert!(!shared.deserted());
        drop(two);
        assert!(shared.deserted());
    }
}
