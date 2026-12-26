# write-api: Write's backend

Last updated: 2026-12-26

## What this is

One Rust program (axum) that holds all docs, folders, comments and sharing. The website's server, the `write` command
line, and interfaces and apps made by others call it. The routes are in [`docs/api.md`](../../docs/api.md) and
[`docs/openapi.json`](../../docs/openapi.json); a running backend serves the same two at `/v1/interface-api` and
`/openapi.json`.

## How it works

**A request.** `main.rs` lists every route. `auth.rs` checks the Accounts access token: its signature here, and with
Accounts whether it is still active. `access.rs` decides the role on that doc (viewer, commenter, editor, owner). The
handler then works on Postgres, or on the live doc for anything that touches text.

**A doc's text.** An open doc is one Yjs document in memory, called a room (`rooms.rs`).

1. The browser asks `POST /v1/docs/{id}/live` for a ticket that lasts ten minutes (`live.rs`).
2. It opens the WebSocket `/v1/live/{id}` with that ticket. The role is checked again.
3. Each change is checked first: a viewer can't write, and a commenter can only suggest.
4. The change is stored as one row in `doc_updates`, with its author, and sent to everyone in the room.

A Silicon's edit arrives as Markdown (`content.rs`), becomes the smallest possible Yjs change, and enters the same room.
So both can work on a doc at once.

**Files and images from a browser.** `POST /v1/uploads` gives an address that works once, for two minutes, so the browser
sends the file straight here without holding a sign-in token (`live.rs`).

**In the background:** `ting.rs` sends notifications, `mail.rs` sends invitation emails, and `rooms.rs` updates search
and closes rooms nobody used for ten minutes.

| File | What it does |
| --- | --- |
| `library.rs`, `archive.rs`, `views.rs` | docs, folders, trash, archive, transfers, and the JSON they are shown as |
| `sharing.rs`, `visitors.rs` | roles, public links, and asking visitors of a public doc for an email |
| `content.rs`, `convert.rs` | Markdown, edits, files in and out, images, search |
| `comments.rs`, `voice.rs` | comments and voice comments (written out by Deepgram) |
| `versions.rs`, `activity.rs` | versions, comparing, restoring, suggestions, undo |
| `events.rs` | the event stream that lets a Silicon follow a doc |
| `people.rs`, `organizations.rs` | people from Contacts, and work accounts from Organizations |

## Run and test it

It needs Postgres 16 and the local Accounts stack; the [main README](../../README.md#running-it-locally) shows how to
start both. Pandoc, LibreOffice, `pdftotext` and `ffmpeg` are only needed to convert files and for voice comments.

```sh
scripts/dev.sh                  # build and run on http://127.0.0.1:4371
cargo test -p write-api         # unit tests
. scripts/dev-env.sh && node --test e2e/api/*.test.mjs   # end to end, see e2e/README.md
```

`GET /healthz` answers when the program runs, `GET /readyz` when it also reaches the database.

## Settings and addresses

All are read once at start, in `src/config.rs`. The default addresses are in
[`crates/write-endpoints`](../write-endpoints/src/lib.rs). A missing required one stops the
start and is named.

| Setting | What it does |
| --- | --- |
| `WRITE_DATABASE_URL` | Postgres. Required. |
| `WRITE_APP_SECRET` | Write's app secret at Accounts. Required. |
| `WRITE_TICKET_SECRET` | signs live-editing tickets, 32 characters or more. Required. |
| `WRITE_BIND` | the local address it listens on |
| `SILICON_WRITE_BACKEND_URL`, `SILICON_WRITE_URL` | its own public address, and the website's. Both end up in links, so production does not start without them. |
| `SILICON_ACCOUNTS_BACKEND_URL`, `SILICON_CONTACTS_BACKEND_URL`, `SILICON_ORGANIZATIONS_BACKEND_URL` | the other backends it calls |
| `SILICON_TING_BACKEND_URL`, `WRITE_TING_APP_ID` | Ting. Without an address, notifications wait and are not lost. |
| `WRITE_APP_ID` | Write's app id at Accounts |
| `WRITE_ACCOUNTS_WEBHOOK_SECRET` | checks messages from Accounts about changed accounts |
| `WRITE_POSTMARK_TOKEN`, `WRITE_MAIL_FROM` | invitation emails. Without a token they wait. |
| `WRITE_DEEPGRAM_API_KEY` | writes out voice comments |
| `WRITE_DATA_DIR` | the folder for uploaded files |
| `WRITE_PANDOC`, `WRITE_SOFFICE`, `WRITE_PDFTOTEXT`, `WRITE_FFMPEG` | the programs that convert files |
| `WRITE_ENVIRONMENT` | `development` allows plain-http backends, a stand-in for Deepgram, and `/v1/dev/outbox` |
| `WRITE_LOG` | how much it logs |

## Where data is kept

- **Postgres:** everything except files. The tables are made by [`migrations/`](../../migrations), which run at start.
- **`WRITE_DATA_DIR`:** uploaded images, original files and recordings.

A backup needs both, taken at the same moment; `deploy/backup.py` does that.

## Things that surprise people

- Run only **one** copy. Rooms live in memory, so two copies would split a doc's editors.
- No change is ever thinned out: `doc_updates` keeps all of them. A checkpoint every 200 changes only makes opening
  faster.
- Restoring an old version adds a new one. It deletes nothing.
- Images in docs use the website's address (`/assets/…`), not this one's.
- The styled PDF is drawn by the website, because it needs Chrome. The backend checks access and sends the caller there
  with a two-minute ticket; it never calls the website itself. The plain PDF is made here by LibreOffice.
