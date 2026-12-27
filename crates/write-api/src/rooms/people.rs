//! Who has a doc open and where their cursor is, on every copy.
//!
//! Each copy writes its own people to `live_presence` when something about them changed, at most ten times a second
//! per doc, and tells the others to look. A browser renews its state every 15 seconds, so what is written stays
//! fresh; what a copy wrote counts for as long as that copy gives signs of life (`live_copies`), and is deleted at
//! once when a connection ends.
//!
//! A Yjs client can be shown by one connection only, whichever copy that is on: the table's key says so. A browser
//! that comes back through another copy takes its client over, as the same account and with a state that isn't older.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use yrs::sync::awareness::{AwarenessUpdate, AwarenessUpdateEntry};

use super::shared::ALIVE_SECONDS;
use super::{Conn, Room, RoomState, To};
use crate::accounts::Account;
use crate::error::ApiResult;
use crate::ids;
use crate::state::AppState;

/// Between two rounds of writing.
const PAUSE: Duration = Duration::from_millis(100);
/// A cursor with its quote is far smaller. Nobody gets to make every copy carry more.
const MAX_STATE: usize = 16 * 1024;
/// How many Yjs clients one connection can show. A browser has one per doc.
const MAX_CLIENTS: usize = 16;

/// One row of the table, as another copy wrote it. The row of a connection itself has its own number as the client.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Other {
    pub copy: String,
    pub conn: u64,
    pub account: Option<Value>,
    pub account_uuid: Option<String>,
    pub clock: u32,
    pub state: Option<String>,
}

/// One row of the table, as this copy wrote it.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Shown {
    pub conn: u64,
    pub account: Option<Value>,
    pub account_uuid: Option<String>,
    pub clock: u32,
    pub state: Option<String>,
}

/// What a state that arrived for a client is.
#[derive(PartialEq, Debug)]
enum Claim {
    /// The connection's own.
    Own,
    /// Another connection's, which this one only passes on.
    Someones,
}

/// Whether `account` may show `client`, when another copy has it already as `other`.
fn take_over(other: Option<&Other>, account: Option<&Account>, clock: u32) -> Claim {
    match other {
        None => Claim::Own,
        Some(other) => {
            let same = account.is_some_and(|a| other.account_uuid.as_deref() == Some(a.uuid.as_str()));
            if same && clock >= other.clock { Claim::Own } else { Claim::Someones }
        }
    }
}

/// What to write and what to delete so that the table says `wanted` where it said `published`.
fn difference(published: &HashMap<u64, Shown>, wanted: &HashMap<u64, Shown>) -> (Vec<(u64, Shown)>, Vec<(u64, u64)>) {
    let mut write: Vec<_> = wanted.iter().filter(|(client, shown)| published.get(client) != Some(shown)).map(|(c, s)| (*c, s.clone())).collect();
    // In one order on every copy, so that two of them never wait for each other.
    write.sort_by_key(|(client, _)| *client);
    let delete = published
        .iter()
        .filter(|(client, shown)| wanted.get(client).is_none_or(|w| w.conn != shown.conn))
        .map(|(client, shown)| (*client, shown.conn))
        .collect();
    (write, delete)
}

fn person(connection: u64, account: Value, states: &[&str]) -> Value {
    let states: Vec<Value> = states.iter().filter_map(|state| serde_json::from_str(state).ok()).collect();
    let mut person = json!({"connection_id":connection.to_string(),"account":account});
    // Only a currently announced browser presence has a known selection.
    if let Some(selection) = states.iter().find_map(|state| state.get("cursor")) {
        person["selection"] = selection.clone();
    }
    if let Some(location) = states.iter().find_map(|state| crate::events::location(state.get("location")?)) {
        person["location"] = location;
    }
    person
}

/// The caret colour the web editor gives an account (components/editor/editor.tsx, `colourFor`).
fn colour_for(uuid: &str) -> &'static str {
    const COLOURS: [&str; 7] = [
        "#1f5cb1", "#b5531c", "#2f7a4a", "#8a3fa0", "#a0362f", "#2c6f86", "#7a6a1f",
    ];
    let mut hash: u32 = 0;
    for c in uuid.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(u32::from(c));
    }
    COLOURS[hash as usize % COLOURS.len()]
}

fn entry(clock: u32, json: &str) -> AwarenessUpdateEntry {
    AwarenessUpdateEntry { clock, json: Arc::from(json) }
}

fn message(clients: HashMap<yrs::ClientID, AwarenessUpdateEntry>) -> Vec<u8> {
    super::encode(&yrs::sync::Message::Awareness(AwarenessUpdate { clients }))
}

/// An awareness message that says nothing: a sign of life that reaches the page's own code.
pub(super) fn nothing() -> Vec<u8> {
    message(HashMap::new())
}

impl RoomState {
    /// An actual stream owns this presence; editing through HTTP never creates one.
    pub fn join(&mut self, account: Account, caller: crate::auth::Caller) -> u64 {
        let id = loop {
            let id = ids::new_client_id();
            if !self.awareness.contains_key(&id)
                && !self.clients.contains_key(&id)
                && !self.conns.contains_key(&id)
                && !self.others.contains_key(&id)
            {
                break id;
            }
        };
        let value = json!({"user": {"uuid": account.uuid, "id": account.id, "name": if account.display_name.is_empty() {&account.id} else {&account.display_name}, "kind": account.kind, "pfp_url": account.pfp_url, "color": colour_for(&account.uuid)}}).to_string();
        self.joined.insert(id, (account, caller));
        self.awareness.insert(id, (1, value.clone()));
        self.send_awareness(id, 1, &value);
        self.people_changed();
        id
    }

    pub fn leave(&mut self, id: u64) {
        if self.joined.remove(&id).is_some() {
            self.forget_client(id);
            self.people_changed();
        }
    }

    pub fn heartbeat_join(&mut self, id: u64) {
        if self.joined.contains_key(&id)
            && let Some((clock, value)) = self.awareness.get_mut(&id)
        {
            *clock = clock.saturating_add(1);
            let (clock, value) = (*clock, value.clone());
            self.send_awareness(id, clock, &value);
            self.people_changed();
        }
    }

    pub(super) fn connect(&mut self, id: u64, conn: Conn) {
        self.conns.insert(id, conn);
        self.people_changed();
    }

    pub(super) fn remove_connection(&mut self, id: u64) {
        if let Some(conn) = self.conns.remove(&id) {
            for client in conn.awareness {
                self.forget_client(client);
            }
            self.people_changed();
        }
    }

    fn people_changed(&self) {
        self.signals.publish.notify_one();
        self.wake();
    }

    /// A client is gone. The clock stays the same: that is enough to take a state away, and the same browser can
    /// show itself again with the next one.
    fn forget_client(&mut self, client: u64) {
        if let Some((clock, _)) = self.awareness.remove(&client) {
            self.send_awareness(client, clock, "null");
        }
    }

    fn send_awareness(&self, client: u64, clock: u32, json: &str) {
        self.send(&message(HashMap::from([(yrs::ClientID::new(client), entry(clock, json))])), To::Everyone, None);
    }

    /// Everyone's cursors, for a browser that just connected.
    pub(super) fn everyones_awareness(&self) -> Vec<u8> {
        let here = self.awareness.iter().map(|(client, (clock, json))| (*client, *clock, json.as_str()));
        let there = self.others.iter().filter_map(|(client, other)| Some((*client, other.clock, other.state.as_deref()?)));
        message(there.chain(here).map(|(client, clock, json)| (yrs::ClientID::new(client), entry(clock, json))).collect())
    }

    pub fn presence(&self) -> Vec<Value> {
        let mut people: Vec<Value> = self
            .joined
            .iter()
            .map(|(id, (account, _))| person(*id, json!(account), &[]))
            .collect();
        for (id, conn) in &self.conns {
            let states: Vec<&str> = conn.awareness.iter().filter_map(|client| Some(self.awareness.get(client)?.1.as_str())).collect();
            people.push(person(*id, json!(conn.account), &states));
        }
        for (client, other) in self.others.iter().filter(|(client, other)| **client == other.conn) {
            let states: Vec<&str> = self
                .others
                .iter()
                .filter(|(c, o)| *c != client && o.copy == other.copy && o.conn == other.conn)
                .filter_map(|(_, o)| o.state.as_deref())
                .collect();
            people.push(person(*client, json!(other.account), &states));
        }
        people.sort_by(|a, b| {
            a["connection_id"]
                .as_str()
                .cmp(&b["connection_id"].as_str())
        });
        people
    }

    /// Presence: the `user` of every awareness state is set to the connection's real account, so
    /// nobody can show up under someone else's name.
    pub(super) fn announced(&mut self, conn_id: u64, update: AwarenessUpdate) {
        let Some(conn) = self.conns.get(&conn_id) else {
            return;
        };
        let identity = conn.account.clone();
        let mut own = conn.awareness.clone();
        let mut clients = HashMap::new();
        for (client, new) in update.clients {
            let client_id = client.get();
            // Providers relay awareness they receive. Only the connection that first announced a
            // live presence may change it; relayed states never become the relay's own cursors.
            if self.joined.contains_key(&client_id)
                || self.conns.contains_key(&client_id)
                || self.conns.iter().any(|(id, c)| *id != conn_id && c.awareness.contains(&client_id))
                || self
                    .clients
                    .get(&client_id)
                    .is_some_and(|owner| identity.as_ref().is_none_or(|a| a.uuid != *owner))
                || take_over(self.others.get(&client_id), identity.as_ref(), new.clock) != Claim::Own
            {
                continue;
            }
            if self.awareness.get(&client_id).is_some_and(|(clock, _)| *clock >= new.clock) {
                continue;
            }
            if new.json.as_ref() == "null" {
                if !own.remove(&client_id) {
                    continue;
                }
                self.awareness.remove(&client_id);
                clients.insert(client, entry(new.clock, "null"));
                continue;
            }
            if new.json.len() > MAX_STATE || (own.len() >= MAX_CLIENTS && !own.contains(&client_id)) {
                continue;
            }
            let mut value: Value = serde_json::from_str(&new.json).unwrap_or(json!({}));
            if let Some(map) = value.as_object_mut() {
                let color = map
                    .get("user")
                    .and_then(|u| u.get("color"))
                    .cloned()
                    .unwrap_or(json!("#1f5cb1"));
                let user = match &identity {
                    Some(a) => {
                        json!({ "uuid": a.uuid, "id": a.id, "name": if a.display_name.is_empty() { a.id.clone() } else { a.display_name.clone() }, "kind": a.kind, "pfp_url": a.pfp_url, "color": color })
                    }
                    None => {
                        json!({ "id": "", "name": "Someone with the link", "kind": "carbon", "color": color })
                    }
                };
                map.insert("user".into(), user);
            }
            let json = value.to_string();
            self.others.remove(&client_id);
            self.awareness.insert(client_id, (new.clock, json.clone()));
            own.insert(client_id);
            clients.insert(client, entry(new.clock, &json));
        }
        if clients.is_empty() {
            return;
        }
        if let Some(conn) = self.conns.get_mut(&conn_id) {
            conn.awareness = own;
        }
        self.send(&message(clients), To::Everyone, Some(conn_id));
        self.people_changed();
    }

    /// What the table should say about this copy's people.
    fn wanted(&self) -> HashMap<u64, Shown> {
        let mut rows = HashMap::new();
        for (id, (account, _)) in &self.joined {
            let (clock, state) = self.awareness.get(id).cloned().map_or((0, None), |(clock, state)| (clock, Some(state)));
            rows.insert(*id, Shown { conn: *id, account: Some(json!(account)), account_uuid: Some(account.uuid.clone()), clock, state });
        }
        for (id, conn) in &self.conns {
            let account_uuid = conn.account.as_ref().map(|a| a.uuid.clone());
            for client in &conn.awareness {
                if let Some((clock, state)) = self.awareness.get(client) {
                    rows.insert(*client, Shown { conn: *id, account: None, account_uuid: account_uuid.clone(), clock: *clock, state: Some(state.clone()) });
                }
            }
            rows.insert(*id, Shown { conn: *id, account: conn.account.as_ref().map(|a| json!(a)), account_uuid, clock: 0, state: None });
        }
        rows
    }

    /// Another connection shows this client: this copy's one must not.
    fn lose(&mut self, client: u64) {
        for conn in self.conns.values_mut() {
            conn.awareness.remove(&client);
        }
        self.published.remove(&client);
        self.forget_client(client);
    }

    /// Takes over what the table says about the other copies' people, and tells the browsers here what changed.
    fn adopt(&mut self, rows: HashMap<u64, Other>) {
        if rows == self.others {
            return;
        }
        for client in rows.keys() {
            if self.awareness.contains_key(client) && !self.joined.contains_key(client) {
                self.lose(*client);
            }
        }
        let mut clients = HashMap::new();
        for (client, was) in &self.others {
            if was.state.is_some() && rows.get(client).is_none_or(|now| now.state.is_none()) && !self.awareness.contains_key(client) {
                clients.insert(yrs::ClientID::new(*client), entry(was.clock, "null"));
            }
        }
        for (client, now) in &rows {
            if let Some(state) = &now.state
                && self.others.get(client).is_none_or(|was| was.clock != now.clock || was.state != now.state)
            {
                clients.insert(yrs::ClientID::new(*client), entry(now.clock, state));
            }
        }
        self.others = rows;
        if !clients.is_empty() {
            self.send(&message(clients), To::Everyone, None);
        }
        self.wake();
    }
}

/// Writes this copy's people to the table, whenever they changed.
pub(super) async fn publish(state: &AppState, room: &Arc<Room>) -> sqlx::Result<()> {
    let (wanted, write, delete) = {
        let mut inner = room.inner.lock().await;
        if room.signals.publish_all.swap(false, std::sync::atomic::Ordering::Relaxed) {
            inner.published.clear();
        }
        let wanted = inner.wanted();
        let (write, delete) = difference(&inner.published, &wanted);
        (wanted, write, delete)
    };
    if write.is_empty() && delete.is_empty() {
        return Ok(());
    }
    let shared = &state.rooms.shared;
    let mut kept: HashSet<u64> = HashSet::new();
    if !write.is_empty() {
        shared.sign_of_life(state).await?;
    }
    {
        let mut db = state.db.acquire().await?;
        if !delete.is_empty() {
            let (clients, conns): (Vec<i64>, Vec<i64>) = delete.iter().map(|(client, conn)| (*client as i64, *conn as i64)).unzip();
            sqlx::query("delete from live_presence p using unnest($3::bigint[], $4::bigint[]) as gone(client, conn) where p.doc_id = $1 and p.copy = $2 and p.client = gone.client and p.conn = gone.conn")
                .bind(&room.doc_id)
                .bind(&shared.copy)
                .bind(&clients)
                .bind(&conns)
                .execute(&mut *db)
                .await?;
        }
        if !write.is_empty() {
            let clients: Vec<i64> = write.iter().map(|(client, _)| *client as i64).collect();
            let conns: Vec<i64> = write.iter().map(|(_, s)| s.conn as i64).collect();
            let accounts: Vec<Option<String>> = write.iter().map(|(_, s)| s.account.as_ref().map(Value::to_string)).collect();
            let uuids: Vec<Option<String>> = write.iter().map(|(_, s)| s.account_uuid.clone()).collect();
            let clocks: Vec<i64> = write.iter().map(|(_, s)| i64::from(s.clock)).collect();
            let states: Vec<Option<String>> = write.iter().map(|(_, s)| s.state.clone()).collect();
            let rows: Vec<i64> = sqlx::query_scalar(
                "insert into live_presence (doc_id, client, copy, conn, account, account_uuid, clock, state)
                 select $1, r.client, $2, r.conn, r.account::jsonb, r.uuid, r.clock, r.state
                   from unnest($3::bigint[], $4::bigint[], $5::text[], $6::text[], $7::bigint[], $8::text[]) as r(client, conn, account, uuid, clock, state)
                  order by r.client
                 on conflict (doc_id, client) do update
                    set copy = excluded.copy, conn = excluded.conn, account = excluded.account, account_uuid = excluded.account_uuid,
                        clock = excluded.clock, state = excluded.state
                  where live_presence.copy = excluded.copy
                     or (live_presence.account_uuid = excluded.account_uuid and live_presence.clock <= excluded.clock)
                     or not exists (select 1 from live_copies c where c.copy = live_presence.copy and c.seen_at > now() - make_interval(secs => $9))
                 returning client",
            )
            .bind(&room.doc_id)
            .bind(&shared.copy)
            .bind(&clients)
            .bind(&conns)
            .bind(&accounts)
            .bind(&uuids)
            .bind(&clocks)
            .bind(&states)
            .bind(ALIVE_SECONDS)
            .fetch_all(&mut *db)
            .await?;
            kept.extend(rows.into_iter().map(|client| client as u64));
        }
    }
    {
        let mut inner = room.inner.lock().await;
        let refused: Vec<u64> = write.iter().map(|(client, _)| *client).filter(|client| !kept.contains(client)).collect();
        inner.published = wanted;
        for client in &refused {
            inner.published.remove(client);
            if !inner.joined.contains_key(client) && !inner.conns.contains_key(client) {
                inner.lose(*client);
            }
        }
        if !refused.is_empty() {
            room.signals.look.notify_one();
        }
    }
    shared.tell('p', &room.doc_id);
    Ok(())
}

/// Reads who is on the other copies.
pub(crate) async fn look(state: &AppState, room: &Arc<Room>) -> ApiResult<()> {
    type Row = (i64, String, i64, Option<Value>, Option<String>, i64, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "select p.client, p.copy, p.conn, p.account, p.account_uuid, p.clock, p.state
           from live_presence p join live_copies c on c.copy = p.copy
          where p.doc_id = $1 and p.copy <> $2 and c.seen_at > now() - make_interval(secs => $3)",
    )
    .bind(&room.doc_id)
    .bind(&state.rooms.shared.copy)
    .bind(ALIVE_SECONDS)
    .fetch_all(&state.db)
    .await?;
    let rows = rows
        .into_iter()
        .map(|(client, copy, conn, account, account_uuid, clock, state)| {
            (client as u64, Other { copy, conn: conn as u64, account, account_uuid, clock: clock as u32, state })
        })
        .collect();
    room.inner.lock().await.adopt(rows);
    Ok(())
}

pub(super) const fn pause() -> Duration {
    PAUSE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(uuid: &str) -> Account {
        Account { id: format!("c:{uuid}"), ..Account::unknown(uuid) }
    }

    fn other(uuid: Option<&str>, clock: u32) -> Other {
        Other { copy: "two".into(), conn: 9, account: None, account_uuid: uuid.map(str::to_owned), clock, state: Some("{}".into()) }
    }

    fn shown(conn: u64, clock: u32) -> Shown {
        Shown { conn, account: None, account_uuid: None, clock, state: Some("{}".into()) }
    }

    #[test]
    fn only_the_same_account_with_a_state_as_new_takes_a_client_from_another_copy() {
        let (ada, ben) = (account("ada"), account("ben"));
        assert_eq!(take_over(None, None, 1), Claim::Own);
        assert_eq!(take_over(Some(&other(Some("ada"), 5)), Some(&ada), 5), Claim::Own);
        assert_eq!(take_over(Some(&other(Some("ada"), 5)), Some(&ada), 6), Claim::Own);
        // A state it relays is older or the same as the one it got; one of someone else never counts.
        assert_eq!(take_over(Some(&other(Some("ada"), 5)), Some(&ada), 4), Claim::Someones);
        assert_eq!(take_over(Some(&other(Some("ada"), 5)), Some(&ben), 6), Claim::Someones);
        assert_eq!(take_over(Some(&other(Some("ada"), 5)), None, 6), Claim::Someones);
        // Two people without an account are not the same person.
        assert_eq!(take_over(Some(&other(None, 5)), None, 6), Claim::Someones);
    }

    #[test]
    fn only_what_changed_is_written_and_what_left_is_deleted() {
        let published = HashMap::from([(1, shown(1, 1)), (2, shown(1, 7)), (3, shown(3, 2))]);
        assert_eq!(difference(&published, &published), (vec![], vec![]));
        let wanted = HashMap::from([(1, shown(1, 1)), (2, shown(1, 8)), (4, shown(4, 1))]);
        let (write, delete) = difference(&published, &wanted);
        assert_eq!(write, vec![(2, shown(1, 8)), (4, shown(4, 1))]);
        assert_eq!(delete, vec![(3, 3)]);
        // The same browser through a new connection: the old row goes first, then the new one is written.
        let (write, delete) = difference(&published, &HashMap::from([(1, shown(1, 1)), (2, shown(5, 7)), (3, shown(3, 2))]));
        assert_eq!((write, delete), (vec![(2, shown(5, 7))], vec![(2, 1)]));
    }

    #[test]
    fn a_person_has_only_the_selection_their_browser_announced() {
        let plain = person(7, json!(account("ada")), &[]);
        assert_eq!(plain["connection_id"], "7");
        assert!(plain.get("selection").is_none() && plain.get("location").is_none());
        let with = person(7, Value::Null, &[r#"{"user":{}}"#, r#"{"cursor":{"anchor":1}}"#, "not json"]);
        assert_eq!(with["selection"], json!({"anchor":1}));
        assert!(with["account"].is_null());
    }
}
