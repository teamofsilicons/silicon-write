//! Comments. A thread is anchored to a part of the doc by Yjs relative positions, so it stays on
//! its text while the doc changes around it; if its text is deleted the thread stays, showing the
//! text it was on. Silicons anchor by quoting the text exactly, and Silicon Write finds it.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use time::OffsetDateTime;
use unicode_properties::UnicodeEmoji;
use unicode_segmentation::UnicodeSegmentation;
use write_doc::ydoc;

use crate::access::{self, Role};
use crate::accounts::{self, Account};
use crate::auth::{Auth, Caller};
use crate::error::{ApiError, ApiResult};
use crate::ids;
use crate::notify;
use crate::rooms;
use crate::state::AppState;

mod anchoring;

const MAX_BODY: usize = 100_000;
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
// Revisit unresolved results cached before structural review and section recovery were available.
const ANCHOR_RECOVERY_VERSION: i64 = 2;

#[derive(sqlx::FromRow, Clone)]
struct ThreadRow {
    id: String,
    doc_id: String,
    anchor: Value,
    quote: String,
    status: String,
    created_by: String,
    created_at: OffsetDateTime,
    resolved_by: Option<String>,
    resolved_at: Option<OffsetDateTime>,
    activity_version: i64,
}

const THREAD_COLUMNS: &str = "id, doc_id, anchor, quote, status, created_by, created_at, resolved_by, resolved_at, activity_version";

#[derive(sqlx::FromRow, Clone)]
struct CommentRow {
    id: String,
    thread_id: String,
    author_uuid: String,
    body: String,
    recording_id: Option<String>,
    created_at: OffsetDateTime,
    edited_at: Option<OffsetDateTime>,
    deleted_at: Option<OffsetDateTime>,
}

fn rfc3339(t: &OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
}

/// Where a thread's text is now: the current quote, whether its text is gone, and its top-level block.
type Place = (Option<String>, bool, Option<usize>, Option<usize>, Option<(String, Option<String>)>);

/// Where each thread's text is now.
async fn locate(state: &AppState, doc_id: &str, threads: &[ThreadRow]) -> ApiResult<Vec<Place>> {
    fn ranges(thread: &ThreadRow, cached: bool) -> Option<Vec<anchoring::Range>> {
        if cached && let Some(value) = thread.anchor.get("resolved_segments") {
            return serde_json::from_value(value.clone()).ok();
        }
        if let Some(value) = thread.anchor.get("segments") {
            return serde_json::from_value(value.clone()).ok();
        }
        Some(vec![anchoring::Range::new(thread.anchor.get("start")?.as_str()?.to_owned(), thread.anchor.get("end")?.as_str()?.to_owned())])
    }
    let mut anchors: Vec<Option<Vec<anchoring::Range>>> = threads.iter().map(|t| ranges(t, true)).collect();
    let mut points: Vec<Option<String>> = threads.iter().map(|t| {
        t.anchor.get("resolved_start").and_then(Value::as_str)
            .or_else(|| t.anchor.get("start").and_then(Value::as_str)).map(str::to_owned)
    }).collect();
    let (missing, latest) = rooms::with_ydoc(state, doc_id, |y, seq| {
        let frag = ydoc::fragment(y);
        let txn = yrs::Transact::transact(y);
        let map = ydoc::text_map(&txn, &frag);
        let missing = anchors.iter().zip(threads).zip(&points).map(|((ranges, thread), point)| {
            let stale = thread.anchor.get("resolved_seq").and_then(Value::as_i64) != Some(seq)
                || thread.anchor.get("resolved_version").and_then(Value::as_i64) != Some(ANCHOR_RECOVERY_VERSION);
            stale && match ranges {
                Some(ranges) => ranges.iter().any(|range| anchoring::resolve(&txn, &map, range).is_none()),
                None => thread.anchor.get("kind").and_then(Value::as_str) == Some("block")
                    && point.as_ref().is_some_and(|point| B64.decode(point).ok().and_then(|p| ydoc::resolve_position(&txn, &map, &p)).is_none()),
            }
        }).collect::<Vec<_>>();
        (missing, seq)
    }).await?;
    if missing.iter().any(|missing| *missing) {
        let rows: Vec<(i64, String, String, Vec<u8>)> = sqlx::query_as("select seq, author_uuid, origin, update from doc_updates where doc_id = $1 and seq <= $2 order by seq")
            .bind(doc_id).bind(latest).fetch_all(&state.db).await?;
        let restoring = rows.iter().filter(|(_,_,origin,_)| origin == "restore" || origin == "undo").map(|(seq,_,_,_)| *seq).collect();
        let updates: Vec<write_doc::history::StoredUpdate> = rows.into_iter().map(|(seq,author,_,update)| write_doc::history::StoredUpdate {seq, author, update}).collect();
        for (i, thread) in threads.iter().enumerate().filter(|(i, _)| missing[*i]) {
            let seq = match thread.anchor.get("seq").and_then(Value::as_i64) {
                Some(seq) => seq,
                None => sqlx::query_scalar::<_, Option<i64>>("select max(seq) from doc_updates where doc_id = $1 and created_at <= $2")
                    .bind(doc_id).bind(thread.created_at).fetch_one(&state.db).await?.unwrap_or(0),
            };
            let Some(mut original) = ranges(thread, false) else {
                let Some(start) = thread.anchor.get("start").and_then(Value::as_str) else { continue; };
                let recovered = anchoring::recover_section(&updates, &restoring, seq, start)?;
                sqlx::query("update threads set anchor = jsonb_set(jsonb_set(jsonb_set(anchor, '{resolved_start}', $2), '{resolved_seq}', $3), '{resolved_version}', $4) where id = $1")
                    .bind(&thread.id).bind(json!(recovered)).bind(json!(latest)).bind(json!(ANCHOR_RECOVERY_VERSION)).execute(&state.db).await?;
                points[i] = recovered;
                continue;
            };
            // Old anchors predate per-text ranges. Split their selection in its original version.
            if thread.anchor.get("segments").is_none() {
                let old = write_doc::history::replay(updates.iter().filter(|u| u.seq <= seq).map(|u| u.update.as_slice()))?;
                let frag = ydoc::fragment(&old);
                let txn = yrs::Transact::transact(&old);
                let map = ydoc::text_map(&txn, &frag);
                if let Some((a,b)) = original.first().and_then(|r| anchoring::resolve(&txn,&map,r)) {
                    original = anchoring::capture(&txn,&map,a,b);
                }
            }
            let recovered = anchoring::recover(&updates, &restoring, seq, &original)?;
            sqlx::query("update threads set anchor = jsonb_set(jsonb_set(jsonb_set(anchor, '{resolved_segments}', $2), '{resolved_seq}', $3), '{resolved_version}', $4) where id = $1")
                .bind(&thread.id).bind(json!(recovered)).bind(json!(latest)).bind(json!(ANCHOR_RECOVERY_VERSION)).execute(&state.db).await?;
            anchors[i] = Some(recovered);
        }
    }
    rooms::with_ydoc(state, doc_id, |y, _| {
        let frag = ydoc::fragment(y);
        let txn = yrs::Transact::transact(y);
        let map = ydoc::text_map(&txn, &frag);
        threads.iter().zip(&anchors).zip(&points).map(|((thread, ranges), point)| {
            if thread.anchor.get("kind").and_then(Value::as_str) == Some("pdf") { return (None, false, None, None, None); }
            if let Some(ranges) = ranges {
                let surviving: Vec<(&anchoring::Range, (usize,usize))> = ranges.iter().filter_map(|r| anchoring::resolve(&txn, &map, r).map(|range|(r,range))).collect();
                if let (Some((first, (start, _))), Some((last, (_, end)))) = (surviving.iter().min_by_key(|(_,r)|r.0), surviving.iter().max_by_key(|(_,r)|r.1)) {
                    let (start,end) = (*start,*end);
                    let quote = map.slice(start, end).replace('\u{FFFC}', "");
                    let orphaned = quote.trim().is_empty();
                    return (Some(quote), orphaned, map.block_at(start), Some(start), Some((first.start.clone(),Some(last.end.clone()))));
                }
                let point = ranges.iter().find_map(|r| B64.decode(&r.start).ok().and_then(|p| ydoc::resolve_position(&txn,&map,&p)));
                return (None, true, point.and_then(|p|map.block_at(p)), point, None);
            }
            let start = point.as_ref().and_then(|s| B64.decode(s).ok())
                .and_then(|s| ydoc::resolve_position(&txn, &map, &s));
            match start { Some(start) => (None, false, map.block_at(start), Some(start), point.clone().map(|p|(p,None))), None => (None, true, None, None, None) }
        }).collect()
    }).await
}

/// Called in the same transaction as the visible change. The row update serializes
/// activity versions; an author's own activity never acknowledges other actors.
async fn record_activity(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread_id: &str,
    actor: &str,
) -> ApiResult<i64> {
    let version: i64 = sqlx::query_scalar("update threads set activity_version = activity_version + 1 where id = $1 returning activity_version")
        .bind(thread_id).fetch_one(&mut **tx).await?;
    sqlx::query("insert into thread_activity (thread_id, account_uuid, activity_version) values ($1, $2, $3) on conflict (thread_id, account_uuid) do update set activity_version = excluded.activity_version")
        .bind(thread_id).bind(actor).bind(version).execute(&mut **tx).await?;
    Ok(version)
}

async fn thread_views(state: &AppState, threads: Vec<ThreadRow>, viewer: Option<&str>) -> ApiResult<Vec<Value>> {
    if threads.is_empty() {
        return Ok(vec![]);
    }
    let doc_id = threads[0].doc_id.clone();
    let places = locate(state, &doc_id, &threads).await?;
    let ids: Vec<String> = threads.iter().map(|t| t.id.clone()).collect();
    let unread: HashSet<String> = if let Some(viewer) = viewer {
        sqlx::query_scalar::<_, String>("select distinct a.thread_id from thread_activity a left join thread_reads r on r.thread_id = a.thread_id and r.account_uuid = $2 where a.thread_id = any($1) and a.account_uuid != $2 and a.activity_version > coalesce(r.read_version, 0)")
            .bind(&ids).bind(viewer).fetch_all(&state.db).await?.into_iter().collect()
    } else {
        HashSet::new()
    };
    let comments: Vec<CommentRow> = sqlx::query_as("select id, thread_id, author_uuid, body, recording_id, created_at, edited_at, deleted_at from comments where thread_id = any($1) order by created_at")
        .bind(&ids)
        .fetch_all(&state.db)
        .await?;
    let recording_ids: Vec<String> = comments.iter().filter_map(|c| c.recording_id.clone()).collect();
    let recordings: Vec<(String, i64, Option<String>)> = sqlx::query_as("select id, duration_ms, transcript from comment_recordings where id=any($1)")
        .bind(&recording_ids).fetch_all(&state.db).await?;
    let comment_ids: Vec<String> = comments.iter().map(|c| c.id.clone()).collect();
    let reactions: Vec<(String, String, String)> = sqlx::query_as("select comment_id, emoji, account_uuid from reactions where comment_id = any($1) order by created_at")
        .bind(&comment_ids)
        .fetch_all(&state.db)
        .await?;
    let mut uuids: Vec<String> = vec![];
    for t in &threads {
        uuids.push(t.created_by.clone());
        uuids.extend(t.resolved_by.clone());
    }
    uuids.extend(comments.iter().map(|c| c.author_uuid.clone()));
    uuids.extend(reactions.iter().map(|r| r.2.clone()));
    let people = accounts::many(state, &uuids).await?;
    let person = |uuid: &str| people.get(uuid).cloned().unwrap_or_else(|| Account::unknown(uuid));
    let mut out = vec![];
    for (thread, (current, orphaned, block, offset, positioned)) in threads.iter().zip(places) {
        let mut anchor = thread.anchor.clone();
        if let Some((start,end)) = positioned {
            anchor["start"] = json!(start);
            if let Some(end) = end { anchor["end"] = json!(end); }
        }
        let thread_comments: Vec<Value> = comments
            .iter()
            .filter(|c| c.thread_id == thread.id)
            .map(|c| {
                let mut grouped: Vec<(String, Vec<Account>)> = vec![];
                for (comment_id, emoji, account) in &reactions {
                    if *comment_id != c.id {
                        continue;
                    }
                    match grouped.iter_mut().find(|(e, _)| e == emoji) {
                        Some((_, accounts)) => accounts.push(person(account)),
                        None => grouped.push((emoji.clone(), vec![person(account)])),
                    }
                }
                json!({
                    "id": c.id,
                    "author": person(&c.author_uuid),
                    "body": if c.deleted_at.is_some() { String::new() } else { c.body.clone() },
                    "voice": if c.deleted_at.is_some() { None } else { recordings.iter().find(|r| Some(&r.0)==c.recording_id.as_ref()).map(|r| json!({"id":r.0,"duration_ms":r.1,"transcript":r.2})) },
                    "created_at": rfc3339(&c.created_at),
                    "edited_at": c.edited_at.as_ref().map(rfc3339),
                    "deleted": c.deleted_at.is_some(),
                    "reactions": grouped.into_iter().map(|(emoji, accounts)| json!({ "emoji": emoji, "accounts": accounts })).collect::<Vec<_>>(),
                })
            })
            .collect();
        out.push(json!({
            "id": thread.id,
            "anchor": anchor,
            "quote": thread.quote,
            "current_quote": current,
            "orphaned": orphaned,
            "block_index": block,
            "text_offset": offset,
            "status": thread.status,
            "created_by": person(&thread.created_by),
            "created_at": rfc3339(&thread.created_at),
            "resolved_by": thread.resolved_by.as_deref().map(person),
            "resolved_at": thread.resolved_at.as_ref().map(rfc3339),
            "activity_version": thread.activity_version,
            "unread": unread.contains(&thread.id),
            "comments": thread_comments,
        }));
    }
    out.sort_by(|a, b| {
        let order = |v: &Value| -> [f64; 3] {
            if v.pointer("/anchor/kind").and_then(Value::as_str) == Some("pdf") {
                [v.pointer("/anchor/rect/page"), v.pointer("/anchor/rect/y"), v.pointer("/anchor/rect/x")].map(|n| n.and_then(Value::as_f64).unwrap_or(f64::MAX))
            } else {
                [v.get("block_index").and_then(Value::as_f64).unwrap_or(f64::MAX), v.get("text_offset").and_then(Value::as_f64).unwrap_or(f64::MAX), 0.0]
            }
        };
        order(a).into_iter().zip(order(b)).map(|(a, b)| a.total_cmp(&b)).find(|order| !order.is_eq()).unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(out)
}

#[derive(Deserialize)]
pub struct ListQuery {
    status: Option<String>,
}

pub async fn list(State(state): State<AppState>, Auth(caller): Auth, Path(id): Path<String>, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    access::require_doc(&state, Some(&caller), &id, Role::Commenter).await?;
    let filter = match q.status.as_deref().unwrap_or("open") {
        "open" => "and status = 'open'",
        "resolved" => "and status = 'resolved'",
        "all" => "",
        other => return Err(ApiError::invalid(format!("Unknown status `{other}`.")).hint("Use open, resolved or all.")),
    };
    let threads: Vec<ThreadRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("select {THREAD_COLUMNS} from threads where doc_id = $1 {filter} order by created_at")))
        .bind(&id)
        .fetch_all(&state.db)
        .await?;
    let mut views = thread_views(&state, threads, Some(&caller.uuid)).await?;
    // In document order; threads whose text is gone at the end.
    views.sort_by_key(|t| t.get("block_index").and_then(Value::as_u64).unwrap_or(u64::MAX));
    Ok(Json(json!({ "threads": views })))
}

/// Structured all-status context for an already-authorized commenter.
pub async fn snapshot(state: &AppState, doc_id: &str, viewer: &str) -> ApiResult<Vec<Value>> {
    let threads = sqlx::query_as(sqlx::AssertSqlSafe(format!("select {THREAD_COLUMNS} from threads where doc_id = $1 order by created_at")))
        .bind(doc_id).fetch_all(&state.db).await?;
    thread_views(state, threads, Some(viewer)).await
}

/// Commits a visible change together with the event that tells whoever follows the doc, then wakes them on every copy.
/// The event comes last in the transaction: it locks the doc's row, which every other change to the doc needs.
async fn publish_change(state: &AppState, mut tx: sqlx::Transaction<'_, sqlx::Postgres>, doc_id: &str, thread_id: &str, comment_id: Option<&str>, actor: &str, action: &str, version: i64) -> ApiResult<()> {
    let event = json!({"type":"comments", "action":action, "thread_id":thread_id, "comment_id":comment_id, "author_uuid":actor, "activity_version":version});
    crate::events::journal::record(&mut tx, doc_id, &event).await?;
    tx.commit().await?;
    state.rooms.announce(state, doc_id, "threads").await;
    Ok(())
}

/// Open threads as Markdown notes placed after the blocks they're on (for reading with comments).
pub async fn annotations(state: &AppState, doc_id: &str) -> ApiResult<Vec<(usize, String)>> {
    let threads: Vec<ThreadRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("select {THREAD_COLUMNS} from threads where doc_id = $1 and status = 'open' order by created_at")))
        .bind(doc_id)
        .fetch_all(&state.db)
        .await?;
    let views = thread_views(state, threads, None).await?;
    let mut notes: Vec<(usize, String)> = vec![];
    let last_block = rooms::read(state, doc_id).await?.0.blocks.len().saturating_sub(1);
    for t in views {
        let block = t.get("block_index").and_then(Value::as_u64).map(|b| b as usize).unwrap_or(last_block);
        let quote = t.get("current_quote").and_then(Value::as_str).or_else(|| t.get("quote").and_then(Value::as_str)).unwrap_or("");
        let comments = t.get("comments").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut lines = vec![];
        for (i, c) in comments.iter().enumerate() {
            let author = c.pointer("/author/id").and_then(Value::as_str).unwrap_or("someone");
            let body = if c.get("deleted").and_then(Value::as_bool) == Some(true) { "(deleted)".to_owned() } else { annotation_text(c.get("body").and_then(Value::as_str).unwrap_or("")) };
            if i == 0 {
                let id = t.get("id").and_then(Value::as_str).unwrap_or("");
                let short = annotation_text(&quote.chars().take(120).collect::<String>());
                lines.push(format!("> [!comment {id} by {author} on \"{short}\"] {body}"));
            } else {
                lines.push(format!("> ↳ {author}: {body}"));
            }
        }
        notes.push((block, lines.join("\n")));
    }
    Ok(notes)
}

fn annotation_text(text: &str) -> String {
    text.chars().map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect()
}

fn require_active(doc: &access::DocRow) -> ApiResult<()> {
    if doc.deleted_at.is_some() {
        return Err(ApiError::conflict("This doc is in the trash.").hint("Restore it first."));
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Anchor {
    kind: Option<String>,
    start: Option<String>,
    end: Option<String>,
    quote: Option<String>,
    rect: Option<Value>,
}

#[derive(Deserialize)]
pub struct NewThread {
    anchor: Anchor,
    #[serde(default)]
    body: String,
    recording_id: Option<String>,
}

fn check_comment_body(body: &str, has_recording: bool) -> ApiResult<String> {
    let body = body.trim();
    if body.is_empty() && !has_recording {
        return Err(ApiError::invalid("A comment can't be empty."));
    }
    if body.chars().count() > MAX_BODY {
        return Err(ApiError::invalid(format!("A comment can be at most {MAX_BODY} characters.")));
    }
    if body.contains('\0') {
        return Err(ApiError::invalid("A comment can't contain a NUL character."));
    }
    Ok(body.to_owned())
}

/// Finds `quote` once in the doc's text and anchors to it.
async fn anchor_by_quote(state: &AppState, doc_id: &str, quote: &str) -> ApiResult<(String, String)> {
    let needle: Vec<u16> = quote.encode_utf16().collect();
    rooms::with_ydoc(state, doc_id, |y, _| -> ApiResult<(String, String)> {
        let frag = ydoc::fragment(y);
        let txn = yrs::Transact::transact(y);
        let map = ydoc::text_map(&txn, &frag);
        let (hay, mut ranges) = ydoc::quote_map(&txn, &frag, &map);
        let mut found = vec![];
        if !needle.is_empty() && needle.len() <= hay.len() {
            for i in 0..=(hay.len() - needle.len()) {
                if hay[i..i + needle.len()] == needle[..] {
                    found.push(i);
                    if found.len() > 1 {
                        break;
                    }
                }
            }
        }
        // A commenter can also anchor to the visible suggested insertion itself. Prefer the
        // current reading above, so a suggestion inside a sentence never prevents quoting it.
        if found.is_empty() && !needle.is_empty() && needle.len() <= map.text.len() {
            for i in 0..=(map.text.len() - needle.len()) {
                if map.text[i..i + needle.len()] == needle[..] {
                    found.push(i);
                    if found.len() > 1 { break; }
                }
            }
            if !found.is_empty() { ranges = (0..map.text.len()).map(|i|(i,i+1)).collect(); }
        }
        match found.as_slice() {
            [] => Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "no_match", "The quoted text isn't in the doc.").hint("Quote the doc's text exactly as it reads (without Markdown formatting characters).")),
            [_, _, ..] => Err(ApiError::new(StatusCode::CONFLICT, "not_unique", "The quoted text appears more than once.").hint("Quote more of the surrounding text so it appears once.")),
            [at] => {
                let start = ydoc::position_at(&txn, &map, ranges[*at].0, false);
                let end = ydoc::position_at(&txn, &map, ranges[at + needle.len() - 1].1, true);
                match (start, end) {
                    (Some(s), Some(e)) => Ok((B64.encode(s), B64.encode(e))),
                    _ => Err(ApiError::invalid("That text can't be commented on (it spans more than one paragraph).").hint("Quote text from within one paragraph.")),
                }
            }
        }
    })
    .await?
}

pub async fn create(State(state): State<AppState>, Auth(caller): Auth, Path(id): Path<String>, Json(body): Json<NewThread>) -> ApiResult<(StatusCode, Json<Value>)> {
    let (doc, _) = access::require_doc(&state, Some(&caller), &id, Role::Commenter).await?;
    require_active(&doc)?;
    let text = check_comment_body(&body.body, body.recording_id.is_some())?;
    let kind = body.anchor.kind.clone().unwrap_or_else(|| "text".into());
    if !["text", "block", "cell", "image", "pdf"].contains(&kind.as_str()) {
        return Err(ApiError::invalid("The anchor kind must be text, block, cell, image or pdf."));
    }
    if kind == "pdf" {
        if doc.kind != "pdf" {
            return Err(ApiError::invalid("A page area needs a PDF doc."));
        }
        let rect = body.anchor.rect.clone().ok_or_else(|| ApiError::invalid("A comment on a PDF needs the area (`rect` with x, y, w, h and page)."))?;
        check_rect(&rect)?;
        let page = rect.get("page").and_then(Value::as_u64).ok_or_else(|| ApiError::invalid("A comment on a PDF needs the page (`rect.page`)."))?;
        let (bytes, _, _) = crate::content::original_file(&state, &doc).await?;
        let pages = crate::convert::pdf_pages(&state, &bytes).await?;
        if page == 0 || page > pages {
            return Err(ApiError::invalid(format!("Choose a page from 1 to {pages}.")));
        }
        let anchor = json!({ "kind": "pdf", "rect": rect });
        return create_thread(&state, &caller, &doc, &id, anchor, body.anchor.quote.clone().unwrap_or_default(), (text, body.recording_id)).await;
    }
    let (start, end, quote) = match (&body.anchor.start, &body.anchor.quote) {
        (Some(start), _) => {
            for s in [Some(start), body.anchor.end.as_ref()].into_iter().flatten() {
                if B64.decode(s).is_err() {
                    return Err(ApiError::invalid("The anchor's positions must be base64 Yjs relative positions."));
                }
            }
            let quote = quote_at_positions(&state, &id, start, body.anchor.end.as_deref()).await?;
            (start.clone(), body.anchor.end.clone(), quote)
        }
        (None, Some(quote)) if !quote.is_empty() => {
            let (s, e) = anchor_by_quote(&state, &id, quote).await?;
            (s, Some(e), quote.clone())
        }
        _ => return Err(ApiError::invalid("Anchor the comment with editor positions (`start`, `end`) or the exact text (`quote`).")),
    };
    let mut anchor = json!({ "kind": kind, "start": start });
    if let Some(end) = end {
        anchor["end"] = json!(end);
    }
    if let Some(rect) = body.anchor.rect {
        if kind != "image" {
            return Err(ApiError::invalid("An area needs an image or PDF page."));
        }
        check_rect(&rect)?;
        anchor["rect"] = rect;
    }
    if kind == "text" && let Some(end) = anchor.get("end").and_then(Value::as_str) {
        let range = anchoring::Range::new(start.clone(), end.to_owned());
        let (seq, segments) = rooms::with_ydoc(&state, &id, |y, seq| {
            let frag = ydoc::fragment(y);
            let txn = yrs::Transact::transact(y);
            let map = ydoc::text_map(&txn, &frag);
            let segments = anchoring::resolve(&txn, &map, &range).map(|(a,b)| anchoring::capture(&txn,&map,a,b)).unwrap_or_default();
            (seq, segments)
        }).await?;
        if segments.is_empty() { return Err(ApiError::conflict("The selected text changed. Select it again.")); }
        anchor["seq"] = json!(seq);
        anchor["segments"] = json!(segments);
    } else if kind == "block" {
        let seq = rooms::with_ydoc(&state, &id, |y, seq| {
            let frag = ydoc::fragment(y);
            let txn = yrs::Transact::transact(y);
            let map = ydoc::text_map(&txn, &frag);
            B64.decode(&start).ok().and_then(|position| ydoc::resolve_position(&txn, &map, &position)).map(|_| seq)
        }).await?.ok_or_else(|| ApiError::conflict("The selected section changed. Select it again."))?;
        anchor["seq"] = json!(seq);
    }
    create_thread(&state, &caller, &doc, &id, anchor, quote, (text, body.recording_id)).await
}

fn check_rect(rect: &Value) -> ApiResult<()> {
    let number = |key| rect.get(key).and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0 && *n <= 1.0)
        .ok_or_else(|| ApiError::invalid("An area needs numeric x, y, w and h fractions between 0 and 1."));
    let (x, y, w, h) = (number("x")?, number("y")?, number("w")?, number("h")?);
    if w <= 0.0 || h <= 0.0 || x + w > 1.0 || y + h > 1.0 {
        return Err(ApiError::invalid("The area must fit inside its image or page."));
    }
    Ok(())
}

async fn quote_at_positions(state: &AppState, doc_id: &str, start: &str, end: Option<&str>) -> ApiResult<String> {
    let start = B64.decode(start).map_err(|_| ApiError::invalid("Invalid comment position."))?;
    let end = end.map(|s| B64.decode(s)).transpose().map_err(|_| ApiError::invalid("Invalid comment position."))?;
    rooms::with_ydoc(state, doc_id, |y, _| {
        let frag = ydoc::fragment(y);
        let txn = yrs::Transact::transact(y);
        let map = ydoc::text_map(&txn, &frag);
        let from = ydoc::resolve_position(&txn, &map, &start).ok_or_else(|| ApiError::invalid("The comment's start isn't in this doc."))?;
        let to = match &end {
            Some(end) => ydoc::resolve_position(&txn, &map, end).filter(|to| *to > from).ok_or_else(|| ApiError::invalid("The comment's range isn't in this doc."))?,
            None => map.blocks.iter().find(|(s, e, _)| from >= *s && from <= *e).map(|(_, e, _)| *e).ok_or_else(|| ApiError::invalid("The comment isn't on a block in this doc."))?,
        };
        Ok(map.slice(from, to).replace('\u{FFFC}', ""))
    }).await?
}

async fn create_thread(state: &AppState, caller: &Caller, doc: &access::DocRow, id: &str, anchor: Value, quote: String, content: (String, Option<String>)) -> ApiResult<(StatusCode, Json<Value>)> {
    let (text, recording_id) = content;
    let state = state.clone();
    let thread_id = ids::new_id("t");
    let comment_id = ids::new_id("c");
    let quote: String = quote.chars().take(2000).collect();
    let mut tx = state.db.begin().await?;
    crate::voice::attach(&mut tx, recording_id.as_deref(), id, caller).await?;
    sqlx::query("insert into threads (id, doc_id, anchor, quote, created_by) values ($1, $2, $3, $4, $5)")
        .bind(&thread_id)
        .bind(id)
        .bind(&anchor)
        .bind(&quote)
        .bind(&caller.uuid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into comments (id, thread_id, doc_id, author_uuid, body, recording_id) values ($1, $2, $3, $4, $5, $6)")
        .bind(&comment_id)
        .bind(&thread_id)
        .bind(id)
        .bind(&caller.uuid)
        .bind(&text)
        .bind(&recording_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into thread_activity (thread_id, account_uuid, activity_version) values ($1, $2, 1)")
        .bind(&thread_id).bind(&caller.uuid).execute(&mut *tx).await?;
    sqlx::query("insert into thread_reads (thread_id, account_uuid, read_version) values ($1, $2, 1)")
        .bind(&thread_id).bind(&caller.uuid).execute(&mut *tx).await?;
    publish_change(&state, tx, id, &thread_id, Some(&comment_id), &caller.uuid, "created", 1).await?;
    let author = accounts::one(&state, &caller.uuid).await?;
    notify::comment(&state, doc, &thread_id, &comment_id, &author, &text, &quote, false, false).await?;
    Ok((StatusCode::CREATED, Json(one_thread(&state, &thread_id, Some(&caller.uuid)).await?)))
}

async fn one_thread(state: &AppState, thread_id: &str, viewer: Option<&str>) -> ApiResult<Value> {
    let thread: ThreadRow = sqlx::query_as(sqlx::AssertSqlSafe(format!("select {THREAD_COLUMNS} from threads where id = $1")))
        .bind(thread_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("This thread"))?;
    Ok(thread_views(state, vec![thread], viewer).await?.into_iter().next().unwrap_or(Value::Null))
}

async fn thread_for(state: &AppState, caller: &Caller, thread_id: &str) -> ApiResult<(ThreadRow, access::DocRow, Role)> {
    let thread: ThreadRow = sqlx::query_as(sqlx::AssertSqlSafe(format!("select {THREAD_COLUMNS} from threads where id = $1")))
        .bind(thread_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("This thread"))?;
    let (doc, role) = access::require_doc(state, Some(caller), &thread.doc_id, Role::Commenter).await?;
    Ok((thread, doc, role))
}

#[derive(Deserialize)]
pub struct Body {
    #[serde(default)]
    body: String,
    recording_id: Option<String>,
}

pub async fn reply(State(state): State<AppState>, Auth(caller): Auth, Path(thread_id): Path<String>, Json(body): Json<Body>) -> ApiResult<(StatusCode, Json<Value>)> {
    let (thread, doc, _) = thread_for(&state, &caller, &thread_id).await?;
    require_active(&doc)?;
    let text = check_comment_body(&body.body, body.recording_id.is_some())?;
    let comment_id = ids::new_id("c");
    let mut tx = state.db.begin().await?;
    crate::voice::attach(&mut tx, body.recording_id.as_deref(), &thread.doc_id, &caller).await?;
    sqlx::query("insert into comments (id, thread_id, doc_id, author_uuid, body, recording_id) values ($1, $2, $3, $4, $5, $6)")
        .bind(&comment_id)
        .bind(&thread_id)
        .bind(&thread.doc_id)
        .bind(&caller.uuid)
        .bind(&text)
        .bind(&body.recording_id)
        .execute(&mut *tx)
        .await?;
    let version = record_activity(&mut tx, &thread_id, &caller.uuid).await?;
    publish_change(&state, tx, &thread.doc_id, &thread_id, Some(&comment_id), &caller.uuid, "replied", version).await?;
    let author = accounts::one(&state, &caller.uuid).await?;
    notify::comment(&state, &doc, &thread_id, &comment_id, &author, &text, &thread.quote, true, false).await?;
    Ok((StatusCode::CREATED, Json(comment_view(&state, &comment_id).await?)))
}

async fn comment_view(state: &AppState, comment_id: &str) -> ApiResult<Value> {
    let thread_id: String = sqlx::query_scalar("select thread_id from comments where id = $1").bind(comment_id).fetch_one(&state.db).await?;
    let thread = one_thread(state, &thread_id, None).await?;
    Ok(thread
        .get("comments")
        .and_then(Value::as_array)
        .and_then(|cs| cs.iter().find(|c| c.get("id").and_then(Value::as_str) == Some(comment_id)).cloned())
        .unwrap_or(Value::Null))
}

async fn comment_for(state: &AppState, caller: &Caller, comment_id: &str) -> ApiResult<(CommentRow, ThreadRow, access::DocRow, Role)> {
    let comment: CommentRow = sqlx::query_as("select id, thread_id, author_uuid, body, recording_id, created_at, edited_at, deleted_at from comments where id = $1")
        .bind(comment_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("This comment"))?;
    let (thread, doc, role) = thread_for(state, caller, &comment.thread_id).await?;
    Ok((comment, thread, doc, role))
}

pub async fn edit(State(state): State<AppState>, Auth(caller): Auth, Path(comment_id): Path<String>, Json(body): Json<Body>) -> ApiResult<Json<Value>> {
    let (comment, thread, doc, _) = comment_for(&state, &caller, &comment_id).await?;
    require_active(&doc)?;
    if comment.author_uuid != caller.uuid {
        return Err(ApiError::forbidden("Only the comment's author can edit it."));
    }
    if comment.deleted_at.is_some() {
        return Err(ApiError::conflict("This comment was deleted."));
    }
    let text = check_comment_body(&body.body, comment.recording_id.is_some())?;
    let mut tx = state.db.begin().await?;
    // Serialize replacements so every accepted text is the current body or a revision.
    let previous: Option<(String, Option<OffsetDateTime>)> = sqlx::query_as("select body, deleted_at from comments where id = $1 for update")
        .bind(&comment_id).fetch_optional(&mut *tx).await?;
    let (previous, deleted_at) = previous.ok_or_else(|| ApiError::not_found("This comment"))?;
    if deleted_at.is_some() {
        return Err(ApiError::conflict("This comment was deleted."));
    }
    if previous == text {
        tx.rollback().await?;
        return Ok(Json(comment_view(&state, &comment_id).await?));
    }
    sqlx::query("insert into comment_revisions (comment_id, body) values ($1, $2)").bind(&comment_id).bind(&previous).execute(&mut *tx).await?;
    sqlx::query("update comments set body = $2, edited_at = now() where id = $1").bind(&comment_id).bind(&text).execute(&mut *tx).await?;
    sqlx::query("insert into activity (doc_id, actor_uuid, kind, data) values ($1, $2, 'comment.edited', $3)")
        .bind(&thread.doc_id).bind(&caller.uuid).bind(json!({ "thread": thread.id, "comment": comment_id, "before": previous, "after": text })).execute(&mut *tx).await?;
    let version = record_activity(&mut tx, &thread.id, &caller.uuid).await?;
    publish_change(&state, tx, &thread.doc_id, &thread.id, Some(&comment_id), &caller.uuid, "edited", version).await?;
    // Newly mentioned people hear about it (the others were told already).
    let author = accounts::one(&state, &caller.uuid).await?;
    notify::comment(&state, &doc, &thread.id, &comment_id, &author, &text, &thread.quote, false, true).await?;
    Ok(Json(comment_view(&state, &comment_id).await?))
}

pub async fn delete(State(state): State<AppState>, Auth(caller): Auth, Path(comment_id): Path<String>) -> ApiResult<StatusCode> {
    let (comment, thread, doc, role) = comment_for(&state, &caller, &comment_id).await?;
    require_active(&doc)?;
    if comment.author_uuid != caller.uuid && role != Role::Owner {
        return Err(ApiError::forbidden("Only the comment's author or the doc's owner can delete it."));
    }
    let mut tx = state.db.begin().await?;
    let mut activity_version = None;
    let deleted: Option<String> = sqlx::query_scalar("update comments set deleted_at = now() where id = $1 and deleted_at is null returning body")
        .bind(&comment_id).fetch_optional(&mut *tx).await?;
    if let Some(body) = deleted {
        sqlx::query("insert into activity (doc_id, actor_uuid, kind, data) values ($1, $2, 'comment.deleted', $3)")
            .bind(&thread.doc_id).bind(&caller.uuid).bind(json!({ "thread": thread.id, "comment": comment_id, "body": body, "author": comment.author_uuid })).execute(&mut *tx).await?;
        activity_version = Some(record_activity(&mut tx, &thread.id, &caller.uuid).await?);
    }
    match activity_version {
        Some(version) => publish_change(&state, tx, &thread.doc_id, &thread.id, Some(&comment_id), &caller.uuid, "deleted", version).await?,
        None => tx.commit().await?,
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Reaction {
    emoji: String,
}

fn is_emoji(emoji: &str) -> bool {
    emoji.graphemes(true).count() == 1
        && emoji.chars().all(|c| c.is_emoji_char_or_emoji_component())
        && emoji.chars().any(|c| (!c.is_ascii() && c.is_emoji_char() && !matches!(c, '\u{1f3fb}'..='\u{1f3ff}')) || c == '\u{20e3}')
}

pub async fn react(State(state): State<AppState>, Auth(caller): Auth, Path(comment_id): Path<String>, Json(body): Json<Reaction>) -> ApiResult<Json<Value>> {
    let (comment, thread, doc, _) = comment_for(&state, &caller, &comment_id).await?;
    require_active(&doc)?;
    if comment.deleted_at.is_some() {
        return Err(ApiError::conflict("This comment was deleted."));
    }
    let emoji = body.emoji.trim();
    if !is_emoji(emoji) {
        return Err(ApiError::invalid("A reaction is one emoji."));
    }
    let mut tx = state.db.begin().await?;
    // Serialize toggles on this comment; each accepted toggle is one activity.
    let deleted_at: Option<OffsetDateTime> = sqlx::query_scalar("select deleted_at from comments where id = $1 for update")
        .bind(&comment_id).fetch_one(&mut *tx).await?;
    if deleted_at.is_some() {
        return Err(ApiError::conflict("This comment was deleted."));
    }
    let removed = sqlx::query("delete from reactions where comment_id = $1 and account_uuid = $2 and emoji = $3")
        .bind(&comment_id)
        .bind(&caller.uuid)
        .bind(emoji)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if removed == 0 {
        sqlx::query("insert into reactions (comment_id, account_uuid, emoji) values ($1, $2, $3) on conflict do nothing")
            .bind(&comment_id)
            .bind(&caller.uuid)
            .bind(emoji)
            .execute(&mut *tx)
            .await?;
    }
    let version = record_activity(&mut tx, &thread.id, &caller.uuid).await?;
    publish_change(&state, tx, &thread.doc_id, &thread.id, Some(&comment_id), &caller.uuid, "reacted", version).await?;
    Ok(Json(comment_view(&state, &comment_id).await?))
}

pub async fn resolve(State(state): State<AppState>, Auth(caller): Auth, Path(thread_id): Path<String>) -> ApiResult<Json<Value>> {
    let (thread, doc, _) = thread_for(&state, &caller, &thread_id).await?;
    require_active(&doc)?;
    let mut tx = state.db.begin().await?;
    let mut activity_version = None;
    let changed = sqlx::query("update threads set status = 'resolved', resolved_by = $2, resolved_at = now() where id = $1 and status != 'resolved'").bind(&thread_id).bind(&caller.uuid).execute(&mut *tx).await?.rows_affected() != 0;
    if changed {
        sqlx::query("insert into activity (doc_id, actor_uuid, kind, data) values ($1, $2, 'thread.resolved', $3)")
            .bind(&thread.doc_id).bind(&caller.uuid).bind(json!({ "thread": thread_id, "quote": thread.quote })).execute(&mut *tx).await?;
        activity_version = Some(record_activity(&mut tx, &thread_id, &caller.uuid).await?);
    }
    match activity_version {
        Some(version) => publish_change(&state, tx, &thread.doc_id, &thread.id, None, &caller.uuid, "resolved", version).await?,
        None => tx.commit().await?,
    }
    if changed {
        let resolver = accounts::one(&state, &caller.uuid).await?;
        notify::thread_resolved(&state, &doc, &thread_id, &thread.created_by, &resolver, &thread.quote).await?;
    }
    Ok(Json(one_thread(&state, &thread_id, Some(&caller.uuid)).await?))
}

pub async fn reopen(State(state): State<AppState>, Auth(caller): Auth, Path(thread_id): Path<String>) -> ApiResult<Json<Value>> {
    let (thread, doc, _) = thread_for(&state, &caller, &thread_id).await?;
    require_active(&doc)?;
    let mut tx = state.db.begin().await?;
    let mut activity_version = None;
    if sqlx::query("update threads set status = 'open', resolved_by = null, resolved_at = null where id = $1 and status != 'open'").bind(&thread_id).execute(&mut *tx).await?.rows_affected() != 0 {
        sqlx::query("insert into activity (doc_id, actor_uuid, kind, data) values ($1, $2, 'thread.reopened', $3)")
            .bind(&thread.doc_id).bind(&caller.uuid).bind(json!({ "thread": thread_id })).execute(&mut *tx).await?;
        activity_version = Some(record_activity(&mut tx, &thread_id, &caller.uuid).await?);
    }
    match activity_version {
        Some(version) => publish_change(&state, tx, &thread.doc_id, &thread.id, None, &caller.uuid, "reopened", version).await?,
        None => tx.commit().await?,
    }
    Ok(Json(one_thread(&state, &thread_id, Some(&caller.uuid)).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    activity_version: i64,
}

/// Acknowledge only activity the client displayed, never a concurrently arriving reply.
pub async fn mark_read(
    State(state): State<AppState>,
    Auth(caller): Auth,
    Path(thread_id): Path<String>,
    Json(body): Json<Read>,
) -> ApiResult<Json<Value>> {
    let (thread, _, _) = thread_for(&state, &caller, &thread_id).await?;
    if body.activity_version < 0 || body.activity_version > thread.activity_version {
        return Err(ApiError::invalid(
            "The activity version must be a version already observed on this thread.",
        )
        .hint("Read the thread and send its activity_version."));
    }
    let changed = sqlx::query("insert into thread_reads (thread_id, account_uuid, read_version) values ($1, $2, $3) on conflict (thread_id, account_uuid) do update set read_version = excluded.read_version, read_at = now() where thread_reads.read_version < excluded.read_version")
        .bind(&thread_id).bind(&caller.uuid).bind(body.activity_version).execute(&state.db).await?.rows_affected() != 0;
    let (activity_version, read_version, unread): (i64, i64, bool) = sqlx::query_as("select t.activity_version, r.read_version, exists(select 1 from thread_activity a where a.thread_id = t.id and a.account_uuid != $2 and a.activity_version > r.read_version) from threads t join thread_reads r on r.thread_id = t.id and r.account_uuid = $2 where t.id = $1")
        .bind(&thread_id).bind(&caller.uuid).fetch_one(&state.db).await?;
    if changed {
        // Other tabs for this account refetch their own read state. No person's
        // cursor or reading activity is sent to the other people in the room.
        state
            .rooms
            .notify(&state, &thread.doc_id, json!({ "type": "threads" }))
            .await;
    }
    Ok(Json(
        json!({ "activity_version": activity_version, "read_version": read_version, "unread": unread }),
    ))
}
