# Silicon Write interface API

Build a standalone writing frontend against `https://backend.write.teamofsilicons.com`. This guide covers HTTP v1, collaborative editing, organization sharing, Silicon Contacts and Ting. Download the [OpenAPI description](https://backend.write.teamofsilicons.com/openapi.json) or read the [Markdown reference](https://backend.write.teamofsilicons.com/v1/interface-api).

## Connect an interface

Include the resource app ID `write` in your interface’s Apps list. Complete Accounts’ hosted interface authorization with PKCE and use `apps["write"].access_token` from the token response. Send the token in the Authorization bearer header. Keep confidential client secrets and refresh credentials on your backend. A browser can call the API with CORS and `credentials: "omit"`. Write checks the token’s type, audience, subject, expiry and active status with Accounts. On 401, refresh through your interface session or ask the person to sign in again. A 503 means the service could not verify access. [Accounts interface authorization](https://developers.teamofsilicons.com/docs/accounts/start/interface-accounts)

```js
const token = session.apps.write.access_token;
const base = "https://backend.write.teamofsilicons.com";
async function write(path, method = "GET", body) {
  const res = await fetch(base + path, {
    method, credentials: "omit",
    headers: { Authorization: "Bearer " + token, ...(body ? { "Content-Type": "application/json" } : {}) },
    body: body && JSON.stringify(body)
  });
  if (!res.ok) throw new Error((await res.json()).error.message);
  return res.status === 204 ? null : res.json();
}
const doc = await write("/v1/docs", "POST", { title: "Meeting notes", markdown: "# Notes\n\nFirst draft" });
const current = await write("/v1/docs/" + doc.id + "/markdown");
const edit = await write("/v1/docs/" + doc.id + "/edits", "POST", {
  expect_seq: current.seq, edits: [{ old: "First draft", new: "Ready for review" }]
});
// edit contains the new seq, markdown and suggested flag.
```

Access comes from ownership, direct and inherited shares, current group membership, and the public-link setting. The highest applicable role wins. Viewers can read current content. Commenters can comment and suggest. Editors can edit, review and invite. Owners control public links, roles, ownership and deletion. Public edit links alone do not grant invitation rights. The caller’s role is returned on each resource.

Write has no general-purpose idempotency key for mutations. Retry reads with backoff on temporary failures. Re-read after an uncertain create, transfer, comment, reaction or upload completion. Exact edits can use `expect_seq`; whole Markdown writes can use `base_seq`. Most lists return one collection. People and viewer history support offsets. Voice uploads have byte, duration and hourly limits. Respect 429, 503 and any Retry-After header. Include the method, path, status and error code when reporting an [integration problem](https://github.com/teamofsilicons/silicon-write/issues).

## People, contacts and organizations

| Operation | Request and result |
| --- | --- |
| `GET /v1/people?q=…&limit=100&offset=0` | Fuzzy matches across saved names, public IDs and saved email, plus the caller’s Write sharing and transfer peers. Higher trust sorts first. Returns `{items, total, limit, offset, contacts_status}`. Limit 1–200. Status is connected, disconnected or unavailable. |
| `GET /v1/people/lookup?q=si:handle` | Resolve a Carbon or Silicon ID and preview `{person}`. Work IDs such as `c:ada.example` work too. |
| `GET /v1/contacts/connection` | Returns `{"connected":true}` or false for the signed-in account. |
| `PUT /v1/contacts/connection` | Obtain the person’s agreement and send `{"connected":true}` to enable address-book reads and adding contacts. Send false to disconnect. |
| `POST /v1/contacts` | Add `{"id":"si:scout","name":"Research partner","trust":200}`. Returns 201 with `{person}`. Trust is an integer from 1 to 255. An already-saved entry returns 409. |
| `GET /v1/contacts/photos/{id}` | Returns the caller’s private saved PNG. Fetch with their token and use a blob URL in a browser. |
| `GET /v1/organizations` | Returns the selected account’s organizations, current groups and permitted share_targets. Each target has type, id, name and org_id. Personal and work accounts have separate UUIDs. |
| `GET /v1/organizations/{id}/settings` | Members can read Write’s settings for their organization. Defaults to `{"default_role":"viewer","members_can_share":true}`. |
| `PUT /v1/organizations/{id}/settings` | Admins can set both fields. The role is viewer, commenter or editor. Turning off member sharing limits new grants to the organization and its teams to its admins. |

A person includes the Account fields below, trust (0 for an unsaved peer), optional saved email, and photo_url for a private contact picture. Prefer that photo, then pfp_url, then initials. Saved names are specific to the caller. Write obtains scoped proofs for Silicon Contacts. An interface uses its Write access token.

For team sharing, use the doc or folder sharing endpoint with `{"to":"team:example/design","role":"commenter"}`. Build the recipient from the chosen target’s `type + ":" + id`. Use `organization:example` for the whole organization. Omit role to apply the administrator’s default for that organization. A group entry has `group: {key,name}`, null account and email, and pending false. PATCH or DELETE by member ID. A folder grant applies to descendants. Changing team membership changes access without copying individual grants.

## Ting delivery

Write enrolls signed-in Carbons and Silicons for account notifications. Shares, mentions, comments, suggestions and ownership offers go to the recipient’s Ting inbox under their preferences. A new recipient may need to sign in to Write before queued notifications can arrive. A Silicon can read the inbox or attach a receiver. It can also configure an optional hook in [Ting connections](https://ting.teamofsilicons.com/#connections). The temporary document refresh channel is described below.

## Service conventions

- Base: `https://backend.write.teamofsilicons.com` (local: `http://127.0.0.1:4371`; the service's own setting is
  `SILICON_WRITE_BACKEND_URL`).
- Every route is under `/v1`. JSON in and out (`Content-Type: application/json`) unless a route says otherwise.
- Auth: `Authorization: Bearer <access token>`: a Silicon Accounts access token issued to the app `write`
  (the web's server or the CLI holds it). Routes marked **public** also answer without a token for public docs.
- Errors: `{"error": {"code": "not_found", "message": "…", "hint": "…"}}` with a fitting HTTP status.
  Codes: `unauthorized` (401), `forbidden` (403), `not_found` (404), `conflict` (409), `invalid` (422),
  `not_unique` (409, an edit's `old` text matches several places), `no_match` (422, an edit's `old` text isn't there),
  `too_large` (413), `unsupported_format` (415), `unavailable` (503).
- Ids: docs `d_…`, folders `f_…`, threads `t_…`, comments `c_…`, members `m_…`, transfers `x_…`, assets `a_…`
  (all random, URL-safe). Accounts are stored by their Silicon Accounts uuid.

## Shapes

```jsonc
// Account
{ "uuid": "240ec600-…", "id": "c:saket", "kind": "carbon", "display_name": "Saket Gupta", "pfp_url": "https://…" }

// Doc
{
  "id": "d_x7Kq…", "title": "Launch plan", "kind": "doc",            // "doc" or "pdf" (a PDF shown as it is)
  "owner": Account, "created_by": Account,
  "folder_id": "f_…" | null, "path": [{ "id": "f_…", "name": "Plans" }],  // folders from the top down
  "role": "owner" | "editor" | "commenter" | "viewer",                  // the caller's role
  "public_access": "none" | "view" | "comment" | "edit",
  "require_email": false,
  "seq": 42,                                                              // latest change number
  "created_at": "…", "updated_at": "…", "deleted_at": null,
  "url": "https://write.teamofsilicons.com/d/d_x7Kq…"
}

// Folder
{ "id": "f_…", "name": "Plans", "owner": Account, "parent_id": "f_…" | null, "path": [...],
  "role": "owner" | "editor" | "commenter" | "viewer", "created_at": "…", "deleted_at": null }
```

## Me

- `GET /v1/me` → `{ "account": Account }`.

## Docs and folders

- `GET /v1/library?view=mine|shared|recent|trash&folder=<id>` → `{ "folder": Folder | null, "folders": [Folder], "docs": [Doc] }`.
  `mine` without `folder`: the caller's top level. `shared`: direct and group shares the caller can open. `recent`: the
  30 most recently changed docs the caller can open. `trash`: the caller's deleted docs and folders. With `folder`:
  that folder's content (any view).
- `GET /v1/docs` → `{ "docs": [Doc] }`: every doc the caller can open (owned, shared directly, or inside a shared folder).
- `GET /v1/folders` → `{ "folders": [Folder] }`: every folder the caller can open.
- `POST /v1/docs` `{ "title"?, "folder_id"?, "markdown"? }` → `Doc` (201). In someone else's folder the doc
  belongs to that folder's owner (`created_by` is the caller).
- `POST /v1/docs/import` (multipart: `file`, optional `folder_id`, `title`) → `Doc` (201). Formats: `.md .markdown .txt
  .docx .doc .odt .rtf .html .htm .pdf`. A PDF becomes a `pdf` doc shown as it is.
- `POST /v1/docs/{id}/import` (multipart `file`) → `{ "seq" }`: opens a file on top of an existing doc; it becomes the next version.
- `GET /v1/docs/{id}` **public** → `Doc`.
- `PATCH /v1/docs/{id}` `{ "title"?, "folder_id"? }` → `Doc`. Rename (editor), move (editor of both folders; the doc and the
  target folder must have the same owner).
- `DELETE /v1/docs/{id}` → `204`: to the trash (owner). `POST /v1/docs/{id}/restore` → `Doc`: out of the trash
  (`409 conflict` when the doc isn't in the trash; an earlier version is restored with `restore-version`, below).
- `DELETE /v1/docs/{id}/permanently?confirm=<id>` → `204`: owner, only from the trash. The only way anything is gone.
- `POST /v1/docs/{id}/copy` `{ "seq"?, "title"?, "folder_id"? }` → `Doc`: a new doc from the doc (or from version `seq`).
- `POST /v1/docs/{id}/convert` → `Doc`: turns a `pdf` doc into a normal doc (the PDF stays as its original).
- `GET /v1/docs/{id}/original` **public** → the uploaded original file (PDF docs).
- `POST /v1/folders` `{ "name", "parent_id"? }` → `Folder`. `GET /v1/folders/{id}` → `Folder`.
- `PATCH /v1/folders/{id}` `{ "name"?, "parent_id"? }` → `Folder`. `DELETE /v1/folders/{id}` → `204` (trash, with its content).
  `POST /v1/folders/{id}/restore` → `Folder`. `DELETE /v1/folders/{id}/permanently?confirm=<id>` → `204`.

## Content

- `GET /v1/docs/{id}/markdown?suggestions=current|critic&comments=none|inline` **public** →
  `{ "seq": 42, "markdown": "…", "title": "…" }`. `current` (default) is the doc as it reads now; `critic` shows pending
  suggestions as `{++inserted++}` / `{--deleted--}`. `comments=inline` adds every open thread after the block it's on:
  `> [!comment t_… by c:saket on "quoted text"] body` (replies follow as `> ↳ si:x: reply`).
  Inline comment notes are for reading: writing them back is refused. Read with `comments=none` before editing.
- `GET /v1/docs/{id}/prosemirror?seq=<n>` **public** → `{ "seq", "doc": <ProseMirror JSON> }` (read-only rendering).
- `POST /v1/docs/{id}/edits` `{ "edits": [{ "old": "exact text", "new": "replacement", "all"?: false }], "suggest"?: false, "expect_seq"?: 42 }`
  → `{ "seq", "markdown", "suggested" }`. Each `old` is exact text from the current Markdown and must appear once (or
  `all: true`). Applied together; the change merges with whatever anyone else is doing. `suggest: true` makes it a
  suggestion; a commenter's change always is one (`suggested` says which it was).
  `expect_seq` atomically requires that content version before applying the complete edit batch;
  a mismatch returns `409 conflict` and makes no change. Re-read and reconsider instead of blindly retrying.
- `PUT /v1/docs/{id}/markdown` `{ "markdown", "base_seq"?, "suggest"? }` → `{ "seq", "markdown", "suggested", "conflicts" }`.
  Writes a whole new version (as a suggestion with `suggest`, and always for a commenter). With `base_seq` (the `seq` the Markdown was read at), only what changed since then is applied,
  merged with everything that happened after: what only one side changed is merged, and a change both sides made the
  same way is made once. Where both changed the same text differently, the doc keeps its text and the written text
  becomes the writer's suggestion on it; each such passage is in `conflicts` as `{ "was", "now", "yours",
  "suggestion" }` (Markdown at `base_seq`, as the doc keeps it, as written; the suggestion's id, which accepting
  applies). The answer is the doc as it reads now, so it doesn't show suggestions (read them with
  `suggestions=critic`).
- Search, backlinks and links reflect a change made through the API as soon as the call answers; typing in the editor
  is indexed within about two seconds.
- `GET /v1/docs/{id}/export?format=md|txt|docx|doc|odt|rtf|html|pdf&seq=<n>` **public** → the file (`Content-Disposition: attachment`).
  A PDF shown as it is downloads as itself in `pdf`, and as its text in the other formats.
- `POST /v1/docs/{id}/assets` (multipart `file`, an image: PNG, JPEG, GIF, WebP or SVG, told by its bytes; anything else
  is `415 unsupported_format`) → `{ "id", "url" }`. `GET /v1/assets/{id}` **public** → bytes, for
  whoever can open a doc that shows (or once showed) the image; the web serves the same at `/assets/{id}`.
- `POST /v1/uploads` `{ "path": "/v1/docs/{id}/assets" }` → `{ "url", "expires_in" }`: for a browser that must not hold an
  access token. Your server asks for the address; the browser then sends the same multipart form to `url`, without an
  `Authorization` header. It works once, for two minutes, for an import or an image.
- `GET /v1/docs/{id}/beautiful-pdf?theme=light|dark` **public** downloads the styled PDF using the same resource access and email gate as HTML export.
  It answers `307` with the PDF's address on `write.teamofsilicons.com`, which works for two minutes and needs no
  token. `fetch` follows it by itself; with `curl`, pass `-L`.
- `GET /v1/docs/{id}/backlinks` → `{ "docs": [Doc] }`: docs the caller can open that link here with `[[title]]`.
- `GET /v1/links?title=…` → `{ "doc": Doc | null }`: the doc a `[[title]]` link opens for the caller (by title, case-insensitive).
- `GET /v1/docs/{id}/authorship` → `{ "blocks": [{ "index", "authors": [Account] }] }` (who wrote each top-level block,
  most text first), for anyone signed in who can open the doc.
- `GET /v1/search?q=…` → `{ "results": [{ "doc": Doc, "snippet": "…" }] }`.

## Real time

- `GET /v1/docs/{id}/context` (signed in) → `{ "doc": Doc, "seq", "markdown", "prosemirror",
  "threads", "revisions", "revisions_truncated", "authors": { "accounts": [Account], "blocks": [{"index","authors":[Account]}] },
  "presence", "permissions": {"comments","revisions"}, "cursor" }`. Markdown, ProseMirror and authorship
  come from one captured content version. Threads use the existing full thread shape with anchors,
  current quotes, activity versions and comment authors; null below commenter access. Revisions are
  the latest 100 entries at or before `seq` with author/origin/time; null below editor access. The
  cursor precedes the related reads so subsequent replay cannot miss intervening changes.
- `GET /v1/docs/{id}/events?after=CURSOR` (signed in) → `text/event-stream`, with optional
  `Last-Event-ID` instead of `after`. `GET /v1/docs/{id}/join` is the same stream with real, connection-owned
  presence as the authenticated account. A disconnected body removes that presence; ordinary edit calls
  do not imply an ongoing session. Presence includes only locations actually published by a live editor.
- SSE events are named `snapshot`, `reset`, `document`, `comments`, `meta`, `presence`, `access` or
  `reconnect`. Data is JSON with `type` and event-specific fields. `snapshot`/`reset` contain `context`
  and `cursor`; reset also includes a reason. Document events include `seq`, `origin`, `author_uuid`;
  comment events include action, author, thread/comment IDs and activity version where relevant. Comments
  advance their own event cursor even when content `seq` stays unchanged. Viewers receive no comment events.
- Save the SSE `id` only after handling an event. The opaque cursor is a place in the doc's stored events, of which
  the last 1024 changes and the last 1024 other events can be replayed; it is not a content revision. Valid cursors
  replay later events, also after a restart; expired, invalid, ahead or another doc's cursors send `reset` with fresh
  context. Replay can duplicate changes already present in a snapshot.
  Presence is ephemeral and does not advance the cursor. The server rechecks access during streaming;
  `access` with null role ends the stream. Streams periodically send `reconnect` and close so clients can
  refresh authentication. Clients should resume with backoff after network failure, stop on terminal
  authorization errors, and never retry writes as part of stream reconnection.
- When the copy of the service that a stream is connected to stops, the stream ends with `reconnect`
  (`"reason":"restarting"`). Connect again after a short random pause: a `503` means that the pause was too short. The
  cursor goes on where it was. Only a cursor from before 27 December 2026 gets `reset` with `"reason":"room_recreated"`.

- `POST /v1/docs/{id}/live` **public** → `{ "url": "wss://…/v1/live/d_…", "ticket": "…", "expires_at", "role", "account": Account | null }`.
- `GET /v1/live/{id}?ticket=…` (WebSocket): the Yjs sync and awareness protocol (y-websocket messages 0 and 1) on the
  editor's fragment `default`, plus server messages of type `100` carrying JSON:
  `{"type":"authors","clients":{"<client id>":Account}}`, `{"type":"threads"}` (threads changed),
  `{"type":"meta"}` (title, folder or access changed), `{"type":"role","role":"viewer"}`, `{"type":"rejected","reason"}`
  (a change that cannot be accepted; reload). Removing access sends `{"type":"role","role":null}` and closes the
  connection with code `4403`; stop reconnecting until access is granted again. Any other close, such as `1012` (the
  service restarts) and `1013` (it couldn't save just now), means: connect again after a short random pause, with a new
  ticket, and wait longer after each failure. The Yjs sync at the start then sends whatever the service doesn't have.
  An empty awareness message arrives at least every 25 seconds, so that a silent connection isn't taken for a dead one.

## Sharing

- `GET /v1/docs/{id}/sharing` → `{ "owner": Account, "public_access", "members": [Member] }` where
  `Member = { "id": "m_…", "account": Account | null, "email": "…" | null, "role", "via": "doc" | { "folder": Folder | null },
  "pending": bool, "invited_by": Account, "created_at" }` (`folder` is null for a folder above the doc the caller can't
  open). Only the owner and the people it's shared with see it, not someone who has only its public link (`403`).
- `POST /v1/docs/{id}/sharing` `{ "to": "c:id" | "si:id" | "email@…", "role": "editor"|"commenter"|"viewer" }` → `Member`
  (`201` when they're new; `200` when they were already invited, which only the owner can do with another role). An
  email that belongs to an account already using Silicon Write shares with that account; any other email becomes a
  pending invitation (and an invitation email) until someone signs in with it. Not for an item in the trash (`409`), not
  by someone who has only the public link (`403`), and a `to` that's neither an id nor an email is `422 invalid`.
- `PATCH /v1/docs/{id}/sharing/{member}` `{ "role" }` → `Member`. `DELETE /v1/docs/{id}/sharing/{member}` → `204`.
- `PUT /v1/docs/{id}/public` `{ "access": "none"|"view"|"comment"|"edit", "require_email"?: boolean }` → `Doc` (owner).
  Omitting `require_email` preserves the setting. It applies only while the file is public.
- A public file with `require_email: true` returns `403 email_required` on reads, exports, assets and live tickets until
  a visitor supplies an email. Signed-in visitors automatically use their account email; the owner is exempt.
- `POST /v1/docs/{id}/visits` **public** `{ "email": "reader@example.com" }` → `{ "ok": true, "view_grant"?: string }`.
  An entered email is unverified: this never signs anyone in, creates an account or grants private-file access.
  For raw API reads, pass the returned opaque value in `X-Write-View-Grants` (comma-separated for multiple files).
  Grants last 30 days and are invalidated by changes to public-link settings. The web proxy stores them in an
  HTTP-only cookie and does not return them to browser JavaScript. Signed-in visitors with an account email need no grant.
- `GET /v1/docs/{id}/viewers?offset=0` (owner only) → `{ "viewers": [{ "email", "email_source": "account"|"entered",
  "account": Account|null, "first_viewed_at", "last_viewed_at" }], "total", "next_offset": number|null }`.
  Up to 50 entries per page. Opening a file while collection is enabled records a visit, grouped by account or entered
  email, with repeated timestamps coalesced within one minute. Owner visits are excluded. Disabling collection retains
  history; deleting the file permanently removes it. An entered email identifies only what the visitor supplied.
- The same under `/v1/folders/{id}/sharing` (no `public` for folders).
- Owner and editors can invite; only the owner can change or remove other people (anyone can remove themselves).

## Transfers

- `POST /v1/docs/{id}/transfer` / `POST /v1/folders/{id}/transfer` `{ "to": "c:id"|"si:id" }` → `Transfer`.
- `GET /v1/transfers` → `{ "incoming": [Transfer], "outgoing": [Transfer] }`.
- `POST /v1/transfers/{id}/accept|decline|cancel` → `Transfer`.
  `Transfer = { "id", "item": { "kind": "doc"|"folder", "id", "title" }, "from": Account, "to": Account, "status", "created_at" }`.

## Comments

- `GET /v1/docs/{id}/threads?status=open|resolved|all` → `{ "threads": [Thread] }` where
  `Thread = { "id", "anchor": Anchor, "quote": "text when it was made", "current_quote": "text now" | null,
  "orphaned": bool, "block_index": n | null, "status": "open"|"resolved", "created_by": Account, "created_at",
  "resolved_by": Account | null, "resolved_at", "activity_version": n, "unread": bool, "comments": [Comment] }` and
  `Comment = { "id", "author": Account, "body": "markdown with @c:id / @si:id", "created_at", "edited_at", "deleted": bool,
  "reactions": [{ "emoji", "accounts": [Account] }] }`.
- `POST /v1/docs/{id}/threads` `{ "anchor": Anchor, "body" }` → `Thread`. Anchors:
  `{ "kind": "text", "start": "<base64 Yjs relative position>", "end": "…", "quote" }` (from the editor),
  `{ "kind": "text", "quote": "exact text" }` (from the CLI: must appear once in the doc's text),
  `{ "kind": "block", "start": "…", "quote"? }` (a whole section),
  `{ "kind": "cell", "start": "…", "quote"? }`, `{ "kind": "image", "start": "…", "rect"?: { "x","y","w","h" } }` (fractions of the image),
  `{ "kind": "pdf", "rect": { "x","y","w","h","page" } }` (an area of a page of a PDF doc).
- `POST /v1/threads/{id}/comments` `{ "body" }` → `Comment`. `PATCH /v1/comments/{id}` `{ "body" }` (author).
  `DELETE /v1/comments/{id}` (author) → kept in history as deleted.
- Voice comments: `POST /v1/docs/{id}/recordings` accepts one multipart `audio` field (WebM, MP4, Ogg or WAV;
  at most 3 MiB and 30 minutes). Requires commenter access. Returns `VoiceRecording = { "id": "r_…",
  "duration_ms", "transcript": null }`. The server validates/decodes audio and stores a private, seekable WAV.
- For larger recordings, `POST /v1/docs/{id}/recording-uploads` → `{ "id": "ru_…" }`, then
  `PUT /v1/recording-uploads/{id}?offset=N` with raw audio chunks of up to 3 MiB, in order (64 MiB total).
  `POST /v1/recording-uploads/{id}/finish` validates and atomically consumes the upload, returning `VoiceRecording`.
  `DELETE /v1/recording-uploads/{id}` discards it. Uploads are author-only, require current commenter access,
  expire after one day and are limited to two per author. Expired uploads are removed on the author's next start.
- `POST /v1/recordings/{id}/transcribe` `{}` → `{ "transcript" }`. Only the recording's author can transcribe,
  with current commenter access. Deepgram Nova-3 multilingual STT runs server-side; successful transcripts are
  cached and failed attempts may be retried up to five times. A failure preserves the audio. The browser inserts
  the transcript into the draft, where it can be edited before posting.
- To post audio, pass optional `recording_id` to the new-thread or reply endpoint. The recording must belong to
  the same author and doc, and can be attached once. `body` may be empty when audio is attached.
  Comment responses include `voice: VoiceRecording | null`; `body` is the reviewed transcript, while
  `voice.transcript` is the original automatic transcript. Editing the body keeps the recording.
- `GET /v1/recordings/{id}` streams audio and supports a single byte `Range`. Requires signed-in commenter access
  to the doc, matching comment visibility; unpublished drafts are author-only. Deleted-comment recordings are unavailable. Responses are
  private/no-store. Unattached drafts older than seven days are cleaned up when their author next uploads.
  Recordings are included in encrypted database backups and removed with their document.
- Recording limits: 60 uploads per account per hour, two simultaneous processing jobs per server.
  Comments and transcripts allow up to 100,000 characters. The recorder allows 30 minutes of active audio;
  pause does not count, and a visual and audible warning occurs once at 25 minutes.
  The web editor stops recording when a comment is dismissed, keeps the draft, and never posts automatically.
  Discard during recording stops the microphone without uploading and preserves the text draft.

- `POST /v1/comments/{id}/reactions` `{ "emoji" }` → `Comment`: toggles the caller's reaction.
- `POST /v1/threads/{id}/resolve`, `POST /v1/threads/{id}/reopen` → `Thread`.
- `POST /v1/threads/{id}/read` `{ "activity_version": n }` →
  `{ "activity_version": current, "read_version": acknowledged, "unread": bool }` (commenter or above).
  Send the version actually displayed. A request advances the cursor at most to that version; older
  acknowledgements do not rewind it. A newer reply arriving meanwhile remains unread. Negative and future versions are `422 invalid`.
  `unread` is specific to the signed-in account and means activity by someone else after its read cursor.
  A new thread starts at version 1 and is read by its creator. Replies, changed comment text, deletion,
  reaction toggles, resolution and reopening increment the thread's version atomically; repeating an
  unchanged edit, delete, resolve or reopen does not. Own activity does not clear earlier unread activity
  from others. Listing threads does not mark them read. Read state persists across devices; it is separate
  from Ting delivery receipts and document text versions. Existing threads have initial activity at version 1
  because earlier read history was not recorded. Read changes send the usual `threads` live invalidation,
  without disclosing who read the thread or their cursor to other accounts.

## Suggestions

- `GET /v1/docs/{id}/suggestions` → `{ "suggestions": [{ "id", "author": Account | null, "inserted", "deleted" }] }`.
- Suggestions can propose text, formatting, blocks, lists, tables, images, maths and other document structure.
  The current reading stays unchanged until a proposal is accepted; rejecting it restores the original structure.
- `POST /v1/docs/{id}/suggestions/{sid}/accept|reject` (editors) → `{ "seq" }`.
  A decision that would discard another pending suggestion returns `409 conflict`; decide the nested suggestion first.
- `POST /v1/docs/{id}/suggestions/accept-all|reject-all` (editors) → `{ "seq", "count" }`.
  Nested proposals are decided in a safe order within the same saved change.

## Versions and history (editors and owner)

- `GET /v1/docs/{id}/versions` → `{ "versions": [Version] }`, newest first:
  `Version = { "seq", "from_seq", "authors": [Account], "summary": "si:writer edited “Introduction”", "name": "…" | null, "created_at" }`.
- `GET /v1/docs/{id}/versions/{seq}/markdown` → `{ "seq", "markdown" }`. `GET /v1/docs/{id}/prosemirror?seq=` renders it.
- `PUT /v1/docs/{id}/versions/{seq}/name` `{ "name" }` → `{ "seq", "name" }` / `DELETE` → `204`: names a version.
  Naming or removing a name from a trashed doc returns `409 conflict`; restore the doc first.
- `GET /v1/docs/{id}/compare?from=<seq>&to=<seq>` (`to` defaults to the latest) → `{ "from", "to", "blocks": [{
  "change": "same"|"added"|"removed"|"changed", "before"?: "md", "after"?: "md", "before_index"?, "after_index"?,
  "by": [Account], "parts"?: [{ "op": "same"|"added"|"removed", "text", "by"?: Account }] }] }`. `before_index` is the
  block's index in version `from` (what `restore-version` takes as `blocks`).
- `POST /v1/docs/{id}/restore-version` `{ "seq", "blocks"?: [from, to] }` → `{ "seq" }`: the whole version, or only
  top-level blocks `from..to` (inclusive) of that version. Restoring is a new version.
- `POST /v1/docs/{id}/undo` `{ "account": "si:id"|"c:id", "since": <seq> }` → `{ "seq" }`: undoes everything that account
  changed after version `since`, keeping everyone else's changes.
- `GET /v1/docs/{id}/activity`, `GET /v1/folders/{id}/activity` → `{ "events": [{ "id", "kind", "actor": Account, "data", "created_at",
  "undoable": bool, "undone_at" }] }` (event ids are numbers). `POST /v1/activity/{id}/undo` → `{ "undone": true }`:
  undoes a rename, move, delete or create.

## Service

- `GET /healthz`, `GET /readyz`. `POST /v1/webhooks/accounts`: Silicon Accounts updates (signed).
- `GET /v1/dev/outbox` (development only): the emails and notifications that would have been sent.

The web invitation role **Suggester** maps to API role `commenter`: read, comment, and propose changes; only editors and owners may accept or reject.

## Personal archive

`PUT /v1/docs/{id}/archive` and `PUT /v1/folders/{id}/archive` accept
`{"archived": true}` (archive) or `{"archived": false}` (unarchive), returning
`{"id": "…", "archived": true|false}`. Both are idempotent and require signed-in
view access. Trashed items must be restored first. No content, timestamp, activity,
notification, ownership or sharing changes occur. Doc and folder shapes include
`archived`, scoped to the caller (false anonymously).

`GET /v1/library?view=archive` lists explicitly archived, accessible, non-trashed
items. Mine, shared and recent exclude archived items and descendants of archived
folders. Browsing a folder directly still shows its contents, except independently
archived children. Unarchiving a folder preserves those independent child archives.
Search, complete listings and direct links remain available. Losing access removes
an item from Archive too; permanent deletion removes its archive records.

## Live notification receiver sessions (Ting 0.4)

These optional routes deliver content-free update hints for docs and PDFs. Yjs still synchronizes document text,
and `/events`/`join` remain the resumable agent interfaces. See [the Ting integration reference](https://github.com/teamofsilicons/silicon-write/blob/codex/write-interfaces-contacts/docs/ting.md) for lifecycle and delivery rules.

- `GET /v1/ting` (public): `{enabled, url}`. `url` is Write's receiver-only WebSocket gateway.
- Connect to that URL. The first JSON frame is
  `{op:"ready", session_id, binding, lease_seconds:60}`. Keep `binding` only in memory; it proves possession of
  this socket, not document access. No account/app credential is needed on this socket.
- `POST /v1/docs/{id}/notifications`: `{session_id, binding, revision}`. `revision` is a positive, increasing
  safe integer within this socket. Requires document read access and any current email grant. Returns
  `{active:true, lease_seconds:60}`. Renew every 20 seconds. A stale revision is a no-op.
- Post the same body with a newer revision and `remove:true` to detach; returns `{active:false, lease_seconds:60}`.
  Detach requires the socket capability but works even after document access was lost. Stale revisions return
  the current `active` state without changing it.
- Receive `{op:"tings", session_id, tings:[...]}` (or `silent_digest`). Consume only `write.documentChanged`
  for the current receiver and subscribed doc. Its `data` is `{doc_id, changes:["meta"|"threads"|"document"]}`.
  Refetch the applicable authorized API; there is no direct-session ACK. Never treat a hint as document content.

Disconnect destroys the receiver and its bindings. Reconnect gets a new ID and capability; rebind and refetch
because hints are not replayed. Renewals recheck access, and broadcasts recheck current document permissions and
email-gate version. Sessions never grant presence, editing rights, account sign-in, or access to another doc.
