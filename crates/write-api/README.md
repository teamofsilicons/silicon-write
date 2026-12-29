# write-api: Write's backend

Last updated: 2026-12-29

## What this is

One Rust program (axum) that holds all docs, folders, comments and sharing. The website's server, the `write` command
line, and interfaces and apps made by others call it. The routes are in [`docs/api.md`](../../docs/api.md) and
[`docs/openapi.json`](../../docs/openapi.json); a running backend serves the same two at `/v1/interface-api` and
`/openapi.json`.

## How it works

**A request.** `main.rs` lists every route. `auth.rs` checks the Accounts access token with `TokenChecker`: signatures
are verified locally, active answers are remembered per token while listening to Accounts' sign-out feed (so a sign-out
takes effect within seconds, and at most 3 minutes if the feed is down), and irreversible actions (permanent deletion
and ownership transfers) ask Accounts live (`check_live`). `access.rs` decides the role on that doc (viewer, commenter,
editor, owner). The handler then works on Postgres, or on the live doc for anything that touches text.

**A doc's text.** The numbered list of changes in `doc_updates` is the doc. A copy of the program that has the doc open
keeps it in memory as one Yjs document, called a room (`rooms.rs`).

1. The browser asks `POST /v1/docs/{id}/live` for a ticket that lasts ten minutes (`live.rs`).
2. It opens the WebSocket `/v1/live/{id}` with that ticket, on any copy. The role is checked again.
3. Each change locks the doc's row in Postgres and takes over what other copies stored meanwhile. Then it is checked: a
   viewer can't write, and a commenter can only suggest.
4. The change is stored under the next number, with its author. After the commit the room moves on, and everyone in it
   gets the change.
   What arrives on a connection meanwhile waits, and is then stored in one transaction, each change under its own number.
5. A `NOTIFY` tells the other copies to look, and they read what is new (`rooms/shared.rs`). It carries only ids. Every
   three seconds each copy also compares the numbers of its open docs with Postgres, so a lost message costs a moment and
   no text.

A Silicon's edit arrives as Markdown (`content.rs`), becomes the smallest possible Yjs change, and enters the same room.
So both can work on a doc at once.

**Files and images from a browser.** `POST /v1/uploads` gives an address that works once, for two minutes, so the browser
sends the file straight here without holding a sign-in token (`live.rs`).

**In the background:** `ting.rs` sends notifications, `mail.rs` sends invitation emails, `files.rs` deletes the files of
docs that are gone for good, and `rooms/shared.rs` updates search and closes rooms nobody used for ten minutes.
Notifications, emails, files and search are done by one copy each, with a short lease (`timed.rs`, `doc_index_due`).

**Converting files.** This program opens no file from a person itself. It sends them to the converter
([`crates/write-converter`](../write-converter/src/lib.rs)), a program without data, secrets or a network. In development
it may run the converters here instead.

| File | What it does |
| --- | --- |
| `library.rs`, `archive.rs`, `views.rs` | docs, folders, trash, archive, transfers, and the JSON they are shown as |
| `sharing.rs`, `visitors.rs` | roles, public links, and asking visitors of a public doc for an email |
| `content.rs`, `convert.rs` | Markdown, edits, files in and out, images, search |
| `files.rs`, `move_data.rs` | where uploaded files are kept, and copying them there from an old server |
| `database.rs`, `timed.rs`, `stopping.rs` | what several copies need: table versions, leases, and a clean stop |
| `comments.rs`, `voice.rs` | comments and voice comments (written out by Deepgram) |
| `versions.rs`, `activity.rs` | versions, comparing, restoring, suggestions, undo |
| `events.rs` | the event stream that lets a Silicon follow a doc |
| `rooms/draft.rs`, `rooms/people.rs`, `rooms/shared.rs` | a change before Postgres has it; who is in a doc; what the copies tell each other |
| `sealed.rs` | sign-ins that wait in Postgres for a ticket: only the ticket opens them |
| `people.rs`, `organizations.rs` | people from Contacts, and work accounts from Organizations |

## Run and test it

It needs Postgres 16 and the local Accounts stack; the [main README](../../README.md#running-it-locally) shows how to
start both. Pandoc, LibreOffice, `pdftotext` and `ffmpeg` are only needed to convert files and for voice comments.

```sh
scripts/dev.sh                  # build, migrate and run on http://127.0.0.1:4371
cargo test -p write-api         # unit tests
. scripts/dev-env.sh && node --test e2e/api/*.test.mjs   # end to end, see e2e/README.md
```

The program has four commands: `serve` (also without a word), `migrate`, which brings the tables up to date, `move-data`
([how to move](../../deploy/pods/README.md#moving-to-pods)), and `check-docs`, which only reads and checks that every doc
loads completely from its stored changes. `serve` never changes the tables.

`GET /healthz` answers when the program runs, `GET /readyz` when its database answers too, with all the tables it needs.

## Settings and addresses

All are read once at start, in `src/config.rs`. The default addresses are in
[`crates/write-endpoints`](../write-endpoints/src/lib.rs). A missing required one stops the
start and is named. [`.env.example`](../../.env.example) lists all of them with example values.

| Setting | What it does |
| --- | --- |
| `WRITE_DATABASE_URL` | Postgres. Required. |
| `WRITE_DATABASE_CONNECTIONS` | the most connections of one copy, 5 if not set |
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
| `WRITE_FILES_BUCKET` | the S3 bucket for uploaded files. Required, except in development. |
| `WRITE_S3_ENDPOINT` | another address for S3, for example a stand-in |
| `WRITE_CONVERTER_URL` | where the converter answers. Without it, files can't be converted and voice comments not saved. |
| `WRITE_DATA_DIR` | development only: the folder for uploaded files when there is no bucket |
| `WRITE_PANDOC`, `WRITE_SOFFICE`, `WRITE_PDFTOTEXT`, `WRITE_FFMPEG` | development only: the converters, when there is no `WRITE_CONVERTER_URL` |
| `WRITE_ENVIRONMENT` | `development` allows plain-http backends, stand-ins for Deepgram and Postmark, and `/v1/dev/outbox` |
| `WRITE_LOG`, `WRITE_LOG_FORMAT` | how much it logs, and as `json` or `text` |
| `WRITE_KEEP_SERVING_SECONDS` | how long a stopping copy still takes requests: 5, in development 0 |

## Where data is kept

- **Postgres:** everything except files, voice comments included. The tables are made by
  [`migrations/`](../../migrations), which `write-api migrate` runs.
- **An S3 bucket:** uploaded images and original files, under the name in `assets.path`. In development, a folder.

A file is saved before its row, and a row is deleted before its file. So a backup of Postgres first and the files after
it holds every file its rows name.

## Things that surprise people

- Several copies can run at once, and people in one doc may be on different ones. Postgres must be reached directly, not
  through a pooler such as PgBouncer or RDS Proxy: `LISTEN` doesn't work through them, and each change would arrive up to
  three seconds late on the other copies.
- Each copy has one more connection to Postgres than `WRITE_DATABASE_CONNECTIONS`, only for `LISTEN`.
- Who is there, tickets and page notifications are in unlogged tables. Postgres empties them when it breaks down, and the
  copies fill them again within seconds.
- A restart loses nothing that was saved. On SIGTERM the changes that arrived are stored, then live connections close
  with code 1012 and event streams end. Browsers keep what is typed meanwhile and send it when they are back.
- No change is ever thinned out: `doc_updates` keeps all of them. A checkpoint every 200 changes only makes opening
  faster.
- Restoring an old version adds a new one. It deletes nothing.
- Images in docs use the website's address (`/assets/…`), not this one's.
- The styled PDF is drawn by the website, because it needs Chrome. The backend checks access and sends the caller there
  with a two-minute ticket; it never calls the website itself. The plain PDF is made by LibreOffice in the converter.
- An update of the program without `write-api migrate` before it starts and stays "not ready".
