//! A doc's content: Markdown in and out (how Silicons work), exact edits, whole versions written
//! from a pulled copy, files in every format, images, links between docs, who wrote what, and
//! search.

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use write_doc::ydoc::{self, EditMode};
use write_doc::{SuggestionView, WriteOptions};
use yrs::ReadTxn;

use crate::access::{self, DOC_COLUMNS, DocRow, Role};
use crate::accounts;
use crate::activity;
use crate::auth::{Auth, Caller, MaybeAuth, Uploader};
use crate::convert::{self, Opened};
use crate::error::{ApiError, ApiResult};
use crate::ids;
use crate::library;
use crate::rooms::{self, Origin};
use crate::state::AppState;
use crate::views;

const MAX_UPLOAD: usize = 50 * 1024 * 1024;
const MAX_MARKDOWN: usize = 5 * 1024 * 1024;

#[derive(Deserialize)]
pub struct PdfAppearance { theme: Option<String> }
/// The styled PDF is drawn by the site, which has the fonts and styles. This service never calls the
/// site: it checks access and sends the caller there with a short-lived ticket, and the site reads
/// the doc back from [`pdf_source`].
pub async fn beautiful_pdf(State(state): State<AppState>, MaybeAuth(caller): MaybeAuth, Path(id): Path<String>, Query(q): Query<PdfAppearance>) -> ApiResult<Response> {
    let (doc, _) = access::require_doc(&state, caller.as_ref(), &id, Role::Viewer).await?;
    let theme = q.theme.as_deref().unwrap_or("light");
    if !matches!(theme, "light" | "dark") {
        return Err(ApiError::invalid("Choose light or dark for the PDF."));
    }
    let ticket = crate::live::pdf_ticket(&state, caller.as_ref(), &doc).await?;
    let pages = state.config.web_url.trim_end_matches('/');
    Response::builder()
        .status(StatusCode::TEMPORARY_REDIRECT)
        .header(header::LOCATION, format!("{pages}/api/v1/docs/{}/beautiful-pdf?theme={theme}&ticket={ticket}", doc.id))
        .header(header::CACHE_CONTROL, "private, no-store")
        .body(Body::empty())
        .map_err(ApiError::internal)
}

#[derive(Deserialize)]
pub struct PdfTicket { ticket: String }

/// The doc as HTML for whoever a ticket from [`beautiful_pdf`] was given to.
pub async fn pdf_source(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<PdfTicket>) -> ApiResult<Response> {
    let caller = crate::live::pdf_caller(&state, &id, &q.ticket).await?;
    let mut response = export(State(state), MaybeAuth(caller), Path(id), Query(ExportQuery { format: Some("html".into()), seq: None })).await?;
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(response)
}

// ------------------------------------------------------------------------------------------
// Reading
// ------------------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct MarkdownQuery {
    suggestions: Option<String>,
    comments: Option<String>,
}

pub async fn get_markdown(State(state): State<AppState>, MaybeAuth(caller): MaybeAuth, Path(id): Path<String>, Query(q): Query<MarkdownQuery>) -> ApiResult<Json<Value>> {
    let (doc_row, role) = access::require_doc(&state, caller.as_ref(), &id, Role::Viewer).await?;
    let critic = q.suggestions.as_deref() == Some("critic");
    let inline_comments = q.comments.as_deref() == Some("inline");
    if (critic || inline_comments) && role < Role::Commenter {
        return Err(ApiError::forbidden("Only people who can comment see comments and suggestions."));
    }
    let annotations = if inline_comments { crate::comments::annotations(&state, &id).await? } else { vec![] };
    let (doc, seq) = if doc_row.kind == "pdf" { (pdf_doc(&state, &doc_row).await?, doc_row.seq) } else { rooms::read(&state, &id).await? };
    let options = WriteOptions { suggestions: if critic { SuggestionView::Critic } else { SuggestionView::Current }, annotations };
    Ok(Json(json!({ "seq": seq, "markdown": write_doc::to_markdown_with(&doc, &options), "title": doc_row.display_title() })))
}

#[derive(Deserialize)]
pub struct SeqQuery {
    seq: Option<i64>,
}

pub async fn get_prosemirror(State(state): State<AppState>, MaybeAuth(caller): MaybeAuth, Path(id): Path<String>, Query(q): Query<SeqQuery>) -> ApiResult<Json<Value>> {
    let min = if q.seq.is_some() { Role::Editor } else { Role::Viewer };
    let (row, role) = access::require_doc(&state, caller.as_ref(), &id, min).await?;
    if q.seq.is_some_and(|seq| seq < 0 || seq > row.seq) {
        return Err(ApiError::not_found("That version does not exist."));
    }
    let (doc, seq) = match q.seq {
        Some(seq) => (crate::versions::doc_at(&state, &id, seq).await?, seq),
        None => rooms::read(&state, &id).await?,
    };
    // Viewers see the doc as it reads now, without pending suggestions.
    let doc = if role < Role::Commenter { doc.without_suggestions() } else { doc };
    Ok(Json(json!({ "seq": seq, "doc": write_doc::prosemirror::to_json(&doc) })))
}

// ------------------------------------------------------------------------------------------
// Editing
// ------------------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct Edit {
    old: String,
    new: String,
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize)]
pub struct EditsBody {
    edits: Vec<Edit>,
    /// Refuse even a uniquely matching edit if content has changed since it was read.
    expect_seq: Option<i64>,
    #[serde(default)]
    suggest: bool,
}

fn commenter_refusal() -> ApiError {
    ApiError::forbidden("Commenters can only suggest changes to the text.")
        .hint("Images, maths, tables and other structure can only be changed by editors; ask one, or comment instead.")
}

fn suggest_mode(caller: &Caller, suggest: bool) -> EditMode {
    EditMode { suggest: suggest.then(|| (ids::new_id("s"), caller.uuid.clone())) }
}

/// Applies exact replacements to Markdown. Each `old` must be there exactly once (or `all`).
pub fn apply_edits(markdown: &str, edits: &[Edit]) -> ApiResult<String> {
    let mut replacements = vec![];
    for (i, edit) in edits.iter().enumerate() {
        if edit.old.is_empty() {
            return Err(ApiError::invalid(format!("Edit {}: `old` is empty.", i + 1)).hint("Give the exact text to replace."));
        }
        let matches: Vec<usize> = markdown.match_indices(&edit.old).map(|(at, _)| at).collect();
        let count = matches.len();
        if count == 0 {
            return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "no_match", format!("Edit {}: the text to replace isn't in the doc.", i + 1))
                .hint("Read the doc's Markdown again (it may have changed) and copy the text exactly, including formatting characters."));
        }
        if count > 1 && !edit.all {
            return Err(ApiError::new(StatusCode::CONFLICT, "not_unique", format!("Edit {}: the text to replace appears {count} times.", i + 1))
                .hint("Include more of the surrounding text so it appears once, or set `all` to replace every one."));
        }
        for at in matches {
            replacements.push((at, at + edit.old.len(), edit.new.as_str()));
        }
    }
    replacements.sort_by_key(|r| r.0);
    if replacements.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(ApiError::invalid("The edits overlap.").hint("Each edit must replace a separate passage from the Markdown you read."));
    }
    let mut text = String::new();
    let mut at = 0;
    for (start, end, new) in replacements {
        text.push_str(&markdown[at..start]);
        text.push_str(new);
        at = end;
        if text.len() > MAX_MARKDOWN {
            return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "That's more than 5 MB of Markdown."));
        }
    }
    text.push_str(&markdown[at..]);
    if text.len() > MAX_MARKDOWN {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "That's more than 5 MB of Markdown."));
    }
    Ok(text)
}

pub async fn post_edits(State(state): State<AppState>, Auth(caller): Auth, Path(id): Path<String>, Json(body): Json<EditsBody>) -> ApiResult<Json<Value>> {
    let (doc_row, role) = access::require_doc(&state, Some(&caller), &id, Role::Commenter).await?;
    refuse_pdf(&doc_row)?;
    if body.edits.is_empty() {
        return Err(ApiError::invalid("There are no edits."));
    }
    if body.expect_seq.is_some_and(|seq| seq < 0) {
        return Err(ApiError::invalid("expect_seq must be a non-negative revision."));
    }
    // Commenters can only suggest: what they change becomes a suggestion.
    let suggest = body.suggest || role == Role::Commenter;
    let mode = suggest_mode(&caller, suggest);
    let origin = if suggest { Origin::Suggestion } else { Origin::Edit };
    let commenter = role == Role::Commenter;
    let author = caller.uuid.clone();
    let (markdown, seq) = rooms::edit_expecting(&state, &id, &caller.uuid, origin, None, body.expect_seq, |y| {
        let current = ydoc::read_doc(y);
        let before = write_doc::to_markdown(&current);
        let after = apply_edits(&before, &body.edits)?;
        if after == before {
            return Ok(before);
        }
        let base = write_doc::from_markdown(&before);
        let new = write_doc::from_markdown(&after);
        ydoc::with_txn(y, |txn, frag| ydoc::patch(txn, frag, &base, &new, &mode));
        let result = ydoc::read_doc(y);
        if commenter && !rooms::suggestion_only(&current, &result, &author) {
            return Err(commenter_refusal());
        }
        Ok(write_doc::to_markdown(&result))
    })
    .await?;
    Ok(Json(json!({ "seq": seq, "markdown": markdown, "suggested": suggest })))
}

#[derive(Deserialize)]
pub struct PutBody {
    markdown: String,
    base_seq: Option<i64>,
    #[serde(default)]
    suggest: bool,
}

pub async fn put_markdown(State(state): State<AppState>, Auth(caller): Auth, Path(id): Path<String>, Json(body): Json<PutBody>) -> ApiResult<Json<Value>> {
    if body.markdown.lines().any(|line| line.trim_start().starts_with("> [!comment ")) {
        return Err(ApiError::invalid("This Markdown includes comment annotations.")
            .hint("Read the doc's Markdown without comments=inline before writing it back. Comments are edited through threads."));
    }
    if body.markdown.len() > MAX_MARKDOWN {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "That's more than 5 MB of Markdown."));
    }
    let (doc_row, role) = access::require_doc(&state, Some(&caller), &id, Role::Commenter).await?;
    refuse_pdf(&doc_row)?;
    if let Some(base) = body.base_seq
        && (base < 0 || base > doc_row.seq) {
            return Err(ApiError::invalid(format!("base_seq {base} isn't a version of this doc (it's at {}).", doc_row.seq)));
        }
    // Commenters can only suggest: what they change becomes a suggestion.
    let suggest = body.suggest || role == Role::Commenter;
    let mode = suggest_mode(&caller, suggest);
    let new = write_doc::from_markdown(&body.markdown);
    let commenter = role == Role::Commenter;
    let author = caller.uuid.clone();
    let written = rooms::write_version(&state, &id, &caller.uuid, body.base_seq, &new, &mode, |before, after| {
        if commenter && !rooms::suggestion_only(before, after, &author) {
            return Err(commenter_refusal());
        }
        Ok(())
    })
    .await?;
    let (doc, seq_now) = rooms::read(&state, &id).await?;
    // Where the new version met changes made since and both changed the same text: the doc keeps
    // its text, and the new text is a suggestion on it.
    let passage = |blocks: &[write_doc::Block]| write_doc::to_markdown(&write_doc::Doc { blocks: blocks.to_vec() });
    let conflicts: Vec<Value> = written
        .conflicts
        .iter()
        .map(|(c, suggestion)| json!({ "was": passage(&c.base), "now": passage(&c.theirs), "yours": passage(&c.yours), "suggestion": suggestion }))
        .collect();
    Ok(Json(json!({ "seq": written.seq.max(seq_now), "markdown": write_doc::to_markdown(&doc), "suggested": suggest, "conflicts": conflicts })))
}

// ------------------------------------------------------------------------------------------
// Files
// ------------------------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ExportQuery {
    format: Option<String>,
    seq: Option<i64>,
}

fn safe_filename(title: &str) -> String {
    let cleaned: String = title.chars().map(|c| if c.is_alphanumeric() || " -_.()".contains(c) { c } else { '-' }).collect();
    let cleaned = cleaned.trim().trim_matches('.').to_owned();
    if cleaned.is_empty() { "Untitled".into() } else { cleaned.chars().take(120).collect() }
}

/// A Content-Disposition (`attachment` to save the file, `inline` to show it) naming the file the
/// way every client reads it (RFC 6266): a plain ASCII name, and the real one in UTF-8.
fn disposition(kind: &str, filename: &str) -> Option<HeaderValue> {
    let ascii: String = filename.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' { c } else { '_' }).collect();
    let encoded: String = filename.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    HeaderValue::from_str(&format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")).ok()
}

fn attachment(bytes: Vec<u8>, content_type: &str, filename: &str) -> Response {
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    if let Some(value) = disposition("attachment", filename) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

pub async fn export(State(state): State<AppState>, MaybeAuth(caller): MaybeAuth, Path(id): Path<String>, Query(q): Query<ExportQuery>) -> ApiResult<Response> {
    let min = if q.seq.is_some() { Role::Editor } else { Role::Viewer };
    let (doc_row, _) = access::require_doc(&state, caller.as_ref(), &id, min).await?;
    if let Some(seq) = q.seq
        && (seq < 0 || seq > doc_row.seq)
    {
        return Err(ApiError::not_found(&format!("Version {seq}")).hint(format!("This doc's versions go from 0 to {}.", doc_row.seq)));
    }
    // Format names are case-insensitive (`PDF` is `pdf`).
    let format = q.format.as_deref().unwrap_or("md").to_ascii_lowercase();
    let title = doc_row.display_title();
    let doc = if doc_row.kind == "pdf" {
        // A PDF shown as it is: the file itself, or its text in any other format.
        if format == "pdf" {
            let (bytes, _, _) = original_file(&state, &doc_row).await?;
            return Ok(attachment(bytes, "application/pdf", &format!("{}.pdf", safe_filename(&title))));
        }
        pdf_doc(&state, &doc_row).await?
    } else {
        match q.seq {
            Some(seq) => crate::versions::doc_at(&state, &id, seq).await?,
            None => rooms::read(&state, &id).await?.0,
        }
        .without_suggestions()
    };
    let exported = convert::export(&state, &doc, &title, &format).await?;
    Ok(attachment(exported.bytes, exported.content_type, &format!("{}.{}", safe_filename(&title), exported.extension)))
}

struct Upload {
    filename: String,
    bytes: Vec<u8>,
    fields: std::collections::HashMap<String, String>,
}

fn too_large() -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "Files can be at most 50 MB.")
}

/// A multipart upload that couldn't be read: too large (the request is cut off at the body limit),
/// or not a well-formed form.
fn unreadable(error: axum::extract::multipart::MultipartError) -> ApiError {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return too_large();
    }
    ApiError::invalid(format!("The upload couldn't be read: {}", error.body_text()))
}

async fn read_upload(mut multipart: Multipart) -> ApiResult<Upload> {
    let mut file: Option<(String, Vec<u8>)> = None;
    let mut fields = std::collections::HashMap::new();
    while let Some(mut field) = multipart.next_field().await.map_err(unreadable)? {
        let name = field.name().unwrap_or("").to_owned();
        if name == "file" {
            let filename = field.file_name().unwrap_or("upload").to_owned();
            // Read as it arrives, and refuse it as soon as it is more than the limit.
            let mut data = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(unreadable)? {
                if data.len() + chunk.len() > MAX_UPLOAD {
                    return Err(too_large());
                }
                data.extend_from_slice(&chunk);
            }
            file = Some((filename, data));
        } else {
            let value = field.text().await.map_err(unreadable)?;
            fields.insert(name, value);
        }
    }
    let (filename, bytes) = file.ok_or_else(|| ApiError::invalid("Send the file in a multipart field named `file`."))?;
    Ok(Upload { filename, bytes, fields })
}

/// Stores an uploaded file for a doc; returns its id and the URL docs refer to it by. The file comes
/// first: if this copy stops in between, a file nobody knows is left over, never a row without its file.
pub async fn store_asset(state: &AppState, doc_id: &str, owner: &str, filename: &str, content_type: &str, bytes: Vec<u8>) -> ApiResult<(String, String)> {
    let id = ids::new_id("a");
    let relative = format!("assets/{}/{}", &id[2..4], id);
    let size = bytes.len() as i64;
    state.files.save(&relative, content_type, bytes).await.map_err(crate::files::try_again)?;
    sqlx::query("insert into assets (id, doc_id, owner_uuid, content_type, filename, size, path) values ($1, $2, $3, $4, $5, $6, $7)")
        .bind(&id)
        .bind(doc_id)
        .bind(owner)
        .bind(content_type)
        .bind(filename)
        .bind(size)
        .bind(&relative)
        .execute(&state.db)
        .await?;
    Ok((id.clone(), asset_url(state, &id)))
}

/// Images are linked by an unguessable address on the web editor's origin, so anyone with a
/// doc's text can show its images (like anyone with the link).
pub fn asset_url(state: &AppState, id: &str) -> String {
    format!("{}/assets/{}", state.config.web_url.trim_end_matches('/'), id)
}

pub fn asset_id_from_src(state: &AppState, src: &str) -> Option<String> {
    let api = state.config.api_url.trim_end_matches('/');
    let mut candidates = vec![
        format!("{}/assets/", state.config.web_url.trim_end_matches('/')),
        format!("{api}/v1/assets/"),
        "/assets/".to_owned(),
    ];
    if write_endpoints::saved_is(write_endpoints::SAVED_BEFORE_2027, api) {
        candidates.push(format!("{}/v1/assets/", write_endpoints::SAVED_BEFORE_2027));
    }
    candidates.iter().find_map(|prefix| src.strip_prefix(prefix.as_str())).map(|id| id.split(['?', '#']).next().unwrap_or("").to_owned()).filter(|id| id.starts_with("a_"))
}

/// An image in a doc, for anyone who can open a doc that shows it, or ever showed it (`doc_assets`):
/// when a doc goes private or someone loses it, its images go with it.
pub async fn get_asset(State(state): State<AppState>, MaybeAuth(caller): MaybeAuth, Path(id): Path<String>) -> ApiResult<Response> {
    let row: (String, String, String) = sqlx::query_as("select path, content_type, filename from assets where id = $1")
        .bind(&id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::not_found("This file"))?;
    let docs: Vec<DocRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select {DOC_COLUMNS} from docs where id in (select doc_id from doc_assets where asset_id = $1 union select doc_id from assets where id = $1)"
    )))
    .bind(&id)
    .fetch_all(&state.db)
    .await?;
    let mut allowed = false;
    for doc in &docs {
        if access::doc_role(&state, caller.as_ref(), doc).await?.is_some() {
            allowed = true;
            break;
        }
    }
    if !allowed {
        return Err(ApiError::not_found("This file"));
    }
    let bytes = state.files.read(&row.0).await.map_err(crate::files::try_again)?.ok_or_else(|| ApiError::not_found("This file"))?;
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_str(&row.1).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    // Access can end, so only the viewer's own browser keeps it, and not for long.
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=300"));
    response.headers_mut().insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    // An uploaded SVG or HTML file must never run as a page.
    response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"));
    Ok(response)
}

pub async fn upload_asset(State(state): State<AppState>, Uploader(caller): Uploader, Path(id): Path<String>, multipart: Multipart) -> ApiResult<(StatusCode, Json<Value>)> {
    let (doc, _) = access::require_doc(&state, Some(&caller), &id, Role::Commenter).await?;
    let upload = read_upload(multipart).await?;
    // What the bytes are, whatever the file is called.
    let Some(content_type) = convert::image_type(&upload.bytes) else {
        return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_format", "Only images can be added to a doc.").hint("Use PNG, JPEG, GIF, WebP or SVG."));
    };
    let (asset, url) = store_asset(&state, &id, &doc.owner_uuid, &upload.filename, content_type, upload.bytes).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": asset, "url": url }))))
}

/// Uploads a file's images and points the doc at the copies.
async fn adopt_images(state: &AppState, doc_id: &str, owner: &str, doc: &mut write_doc::Doc, images: Vec<(String, Vec<u8>, String)>) -> ApiResult<()> {
    let mut map = std::collections::HashMap::new();
    for (src, bytes, content_type) in images {
        let name = std::path::Path::new(&src).file_name().and_then(|n| n.to_str()).unwrap_or("image").to_owned();
        let (_, url) = store_asset(state, doc_id, owner, &name, &content_type, bytes).await?;
        map.insert(src, url);
    }
    write_doc::pandoc::replace_images(doc, &|src| map.get(src).cloned());
    Ok(())
}

pub async fn import_new(State(state): State<AppState>, Uploader(caller): Uploader, multipart: Multipart) -> ApiResult<(StatusCode, Json<Value>)> {
    let upload = read_upload(multipart).await?;
    let opened = convert::open(&state, &upload.filename, &upload.bytes).await?;
    let title = upload
        .fields
        .get("title")
        .filter(|t| !t.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| std::path::Path::new(&upload.filename).file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled").to_owned());
    let folder = upload.fields.get("folder_id").cloned();
    let doc = match opened {
        Opened::Pdf => {
            let doc = library::create_doc(&state, &caller, &title, folder.as_deref(), None, "pdf", Origin::Import).await?;
            let (asset, _) = store_asset(&state, &doc.id, &doc.owner_uuid, &upload.filename, "application/pdf", upload.bytes).await?;
            sqlx::query("update docs set original_asset = $2 where id = $1").bind(&doc.id).bind(&asset).execute(&state.db).await?;
            access::load_doc(&state, &doc.id).await?
        }
        Opened::Doc { mut doc, images } => {
            let created = library::create_doc(&state, &caller, &title, folder.as_deref(), None, "doc", Origin::Import).await?;
            adopt_images(&state, &created.id, &created.owner_uuid, &mut doc, images).await?;
            rooms::edit(&state, &created.id, &caller.uuid, Origin::Import, None, |y| {
                ydoc::with_txn(y, |txn, frag| ydoc::write_all(txn, frag, &doc));
                Ok(())
            })
            .await?;
            access::load_doc(&state, &created.id).await?
        }
    };
    activity::record(&state, Some(&doc.id), None, &caller.uuid, "doc.imported", json!({ "filename": upload.filename })).await?;
    let role = access::doc_role(&state, Some(&caller), &doc).await?.unwrap_or(Role::Owner);
    Ok((StatusCode::CREATED, Json(serde_json::to_value(views::doc_view(&state, &doc, role, Some(&caller)).await?).unwrap())))
}

/// Opening a file on top of a doc makes it the doc's next version.
pub async fn import_into(State(state): State<AppState>, Uploader(caller): Uploader, Path(id): Path<String>, multipart: Multipart) -> ApiResult<Json<Value>> {
    let (doc_row, _) = access::require_doc(&state, Some(&caller), &id, Role::Editor).await?;
    refuse_pdf(&doc_row)?;
    let upload = read_upload(multipart).await?;
    let Opened::Doc { mut doc, images } = convert::open(&state, &upload.filename, &upload.bytes).await? else {
        return Err(ApiError::invalid("A PDF can't be opened on top of a doc.").hint("Open it as a new doc instead."));
    };
    adopt_images(&state, &id, &doc_row.owner_uuid, &mut doc, images).await?;
    let ((), seq) = rooms::edit(&state, &id, &caller.uuid, Origin::Import, None, |y| {
        let current = ydoc::read_doc(y);
        // A colour the doc already has stays written its way (a file writes `#ff0000` as Word does, `#FF0000`).
        write_doc::pandoc::respell_colours(&mut doc, &current);
        ydoc::with_txn(y, |txn, frag| ydoc::patch(txn, frag, &current, &doc, &EditMode::default()));
        Ok(())
    })
    .await?;
    activity::record(&state, Some(&id), None, &caller.uuid, "doc.imported", json!({ "filename": upload.filename, "seq": seq })).await?;
    Ok(Json(json!({ "seq": seq })))
}

/// A PDF shown as it is has no text of its own to change: it is turned into a doc first.
pub fn refuse_pdf(doc: &DocRow) -> ApiResult<()> {
    if doc.kind == "pdf" {
        return Err(ApiError::conflict("This is a PDF shown as it is, and its text can't be changed.")
            .hint("Turn it into a doc first (POST /v1/docs/{id}/convert, or `write convert`); the PDF stays as its original."));
    }
    Ok(())
}

/// The text of a PDF shown as it is, as a doc: what turning it into a doc would make of it,
/// without turning it.
pub async fn pdf_doc(state: &AppState, doc: &DocRow) -> ApiResult<write_doc::Doc> {
    let (bytes, _, _) = original_file(state, doc).await?;
    convert::pdf_text(state, &bytes).await
}

/// The file a PDF doc was opened from: its bytes, content type and file name.
pub(crate) async fn original_file(state: &AppState, doc: &DocRow) -> ApiResult<(Vec<u8>, String, String)> {
    let asset = doc.original_asset.clone().ok_or_else(|| ApiError::not_found("An original file for this doc"))?;
    let (path, content_type, filename): (String, String, String) =
        sqlx::query_as("select path, content_type, filename from assets where id = $1").bind(&asset).fetch_one(&state.db).await?;
    let bytes = state.files.read(&path).await.map_err(crate::files::try_again)?.ok_or_else(|| ApiError::internal("an original file is missing"))?;
    Ok((bytes, content_type, filename))
}

pub async fn original(State(state): State<AppState>, MaybeAuth(caller): MaybeAuth, Path(id): Path<String>) -> ApiResult<Response> {
    let (doc, _) = access::require_doc(&state, caller.as_ref(), &id, Role::Viewer).await?;
    let (bytes, content_type, filename) = original_file(&state, &doc).await?;
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_str(&content_type).unwrap_or(HeaderValue::from_static("application/pdf")));
    // Shown in the browser, under the name it was opened with.
    if let Some(value) = disposition("inline", &filename) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

/// Turns a PDF shown as it is into a normal doc, from its text. The PDF stays as the original.
pub async fn convert_pdf(State(state): State<AppState>, Auth(caller): Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let (doc_row, _) = access::require_doc(&state, Some(&caller), &id, Role::Editor).await?;
    if doc_row.kind != "pdf" {
        return Err(ApiError::conflict("This is already a doc."));
    }
    let doc = pdf_doc(&state, &doc_row).await?;
    sqlx::query("update docs set kind = 'doc' where id = $1").bind(&id).execute(&state.db).await?;
    rooms::edit(&state, &id, &caller.uuid, Origin::Import, None, |y| {
        let current = ydoc::read_doc(y);
        ydoc::with_txn(y, |txn, frag| ydoc::patch(txn, frag, &current, &doc, &EditMode::default()));
        Ok(())
    })
    .await?;
    activity::record(&state, Some(&id), None, &caller.uuid, "doc.converted", json!({})).await?;
    state.rooms.notify(&state, &id, json!({ "type": "meta" })).await;
    let (doc_row, role) = access::require_doc(&state, Some(&caller), &id, Role::Viewer).await?;
    Ok(Json(serde_json::to_value(views::doc_view(&state, &doc_row, role, Some(&caller)).await?).unwrap()))
}

// ------------------------------------------------------------------------------------------
// Links, authorship, search
// ------------------------------------------------------------------------------------------

/// The docs the caller can open that link here: `[[its title]]`, or for an untitled doc
/// `[[its first line]]`, the whole line, as [`resolve_link`] reads a link (the name shown for an
/// untitled doc is cut short, the name it is linked by isn't).
pub async fn backlinks(State(state): State<AppState>, Auth(caller): Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let (doc, _) = access::require_doc(&state, Some(&caller), &id, Role::Viewer).await?;
    let name = match doc.title.trim() {
        "" => doc.plain_text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or(""),
        title => title,
    };
    // An empty doc with no title has no name a link could use.
    if name.is_empty() {
        return Ok(Json(json!({ "docs": [] })));
    }
    let title = name.to_lowercase();
    let ids = access::accessible_doc_ids(&state, &caller).await?;
    let docs: Vec<DocRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!("select {DOC_COLUMNS} from docs where id = any($1) and id <> $2 and links @> array[$3]::text[] order by updated_at desc")))
        .bind(&ids)
        .bind(&id)
        .bind(&title)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(json!({ "docs": views::doc_views(&state, docs, &caller).await? })))
}

/// Resolves `[[title]]` links from a doc to the docs the caller can open: the doc with that title,
/// or an untitled doc whose first line (its first line with text, trimmed) it is, ignoring case;
/// of several, the one changed last. An empty `[[ ]]` opens nothing.
pub async fn resolve_link(State(state): State<AppState>, Auth(caller): Auth, Query(q): Query<std::collections::HashMap<String, String>>) -> ApiResult<Json<Value>> {
    // Titles never keep a NUL, so a link never needs one either.
    let title = q.get("title").map(|t| t.replace('\0', "").trim().to_lowercase()).unwrap_or_default();
    if title.is_empty() {
        return Ok(Json(json!({ "doc": null })));
    }
    let ids = access::accessible_doc_ids(&state, &caller).await?;
    let doc: Option<DocRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select {DOC_COLUMNS} from docs where id = any($1) and (
            lower(title) = $2
            or (title = '' and lower(regexp_replace(substring(plain_text from '^\\s*([^\\n]*)'), '\\s+$', '')) = $2)
         ) order by updated_at desc limit 1"
    )))
    .bind(&ids)
    .bind(&title)
    .fetch_optional(&state.db)
    .await?;
    match doc {
        Some(doc) => {
            let role = access::doc_role(&state, Some(&caller), &doc).await?.unwrap_or(Role::Viewer);
            Ok(Json(json!({ "doc": views::doc_view(&state, &doc, role, Some(&caller)).await? })))
        }
        None => Ok(Json(json!({ "doc": null }))),
    }
}

/// Who wrote each part of the doc (UNDERSTANDING.md: "Any part of a doc shows who wrote it and
/// when"), for anyone signed in who can open it.
pub async fn authorship(State(state): State<AppState>, Auth(caller): Auth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    access::require_doc(&state, Some(&caller), &id, Role::Viewer).await?;
    let room = state.rooms.get(&state, &id).await?;
    let (per_block, clients) = {
        let inner = room.inner.lock().await;
        inner.usable()?;
        // Authorship splits items, so it reads a copy.
        let copy = ydoc::new_ydoc(1);
        let full = yrs::Transact::transact(&inner.ydoc).encode_state_as_update_v1(&yrs::StateVector::default());
        {
            use yrs::updates::decoder::Decode;
            let mut txn = yrs::Transact::transact_mut(&copy);
            txn.apply_update(yrs::Update::decode_v1(&full).map_err(ApiError::internal)?).map_err(ApiError::internal)?;
        }
        (ydoc::block_authors(&copy), inner.clients.clone())
    };
    let uuids: Vec<String> = clients.values().cloned().collect();
    let people = accounts::many(&state, &uuids).await?;
    let blocks: Vec<Value> = per_block
        .into_iter()
        .enumerate()
        .map(|(index, ids)| {
            let mut authors: Vec<Value> = vec![];
            let mut seen = std::collections::HashSet::new();
            for client in ids {
                if let Some(uuid) = clients.get(&client)
                    && seen.insert(uuid.clone())
                        && let Some(account) = people.get(uuid) {
                            authors.push(serde_json::to_value(account).unwrap_or(Value::Null));
                        }
            }
            json!({ "index": index, "authors": authors })
        })
        .collect();
    Ok(Json(json!({ "blocks": blocks })))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
}

pub async fn search(State(state): State<AppState>, Auth(caller): Auth, Query(q): Query<SearchQuery>) -> ApiResult<Json<Value>> {
    // A NUL can't be in a doc's indexed text or title, nor sent to the database.
    let query = q.q.unwrap_or_default().replace('\0', "");
    let query = query.trim();
    if query.is_empty() {
        return Ok(Json(json!({ "results": [] })));
    }
    let ids = access::accessible_doc_ids(&state, &caller).await?;
    let like = format!("%{}%", query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let rows: Vec<(String, String)> = sqlx::query_as(
        "select id, ts_headline('simple', plain_text, websearch_to_tsquery('simple', $2), 'MaxWords=24, MinWords=10, StartSel=**, StopSel=**') as snippet
         from docs
         where id = any($1) and (search @@ websearch_to_tsquery('simple', $2) or title ilike $3 or plain_text ilike $3)
         order by ts_rank(search, websearch_to_tsquery('simple', $2)) desc, updated_at desc
         limit 50",
    )
    .bind(&ids)
    .bind(query)
    .bind(&like)
    .fetch_all(&state.db)
    .await?;
    let mut results = vec![];
    for (doc_id, snippet) in rows {
        let doc = access::load_doc(&state, &doc_id).await?;
        if let Some(role) = access::doc_role(&state, Some(&caller), &doc).await? {
            results.push(json!({ "doc": views::doc_view(&state, &doc, role, Some(&caller)).await?, "snippet": snippet }));
        }
    }
    Ok(Json(json!({ "results": results })))
}

impl IntoResponse for crate::views::DocView {
    fn into_response(self) -> Response {
        Json(self).into_response()
    }
}
