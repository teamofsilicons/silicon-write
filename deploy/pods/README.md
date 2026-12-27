# pods: Write's backend in pods

Last updated: 2026-12-26

## What this is

A pod is one running copy of a program in its own small box. It keeps nothing for itself: it can be stopped at any
moment, a new one starts with nothing, and everything that was saved is there. [`deploy/pod.yaml`](../pod.yaml) says
what the pods need. This folder tests that it is true.

Write runs as **one to six copies**, and any copy can answer any request. People who write in one doc may be on different
copies: Postgres puts their changes in order, and tells every copy about them
([how](../../crates/write-api/README.md#how-it-works)). At an update new copies start before the old ones stop.

| File | What it does |
| --- | --- |
| `test.sh` | runs everything that must pass before the backend goes live |
| `live-copies.mjs` | live writing with two copies: people on both write in one doc while one copy is stopped, one is killed, one freezes, and Postgres is away for a moment and breaks down once |
| `two-copies.sh` | two copies side by side: everything besides live writing |
| `restart.sh` | one copy, stopped in the middle of work, gently and hard; messages; every API call; `migrate`; a start with production's settings |
| `live-restart.mjs` | live writing through a restart: several people type while the backend is stopped and then killed |
| `live-update.mjs` | an update while people write: the version before, with its own tables, next to the new one. Run it by hand with two images |
| `unfinished-edits.mjs` | an edit whose caller is gone before it is saved, and a connection to Postgres that breaks during the commit: every change is there once or not at all, and no connection keeps an open transaction |
| `check-docs.mjs` | `write-api check-docs`, which checks that every doc loads completely from its stored changes |
| `move-data-test.sh` | tests the command that copies the old server's files into the bucket |
| `every-call.mjs` | makes every call of `docs/openapi.json`: the normal case, without a sign-in, with somebody else's, with wrong input |
| `checks.mjs` | the other steps of the tests |
| `box-tests.sh` | tests the box around the converters, in Docker as a pod runs |
| `live-stack.mjs`, `live-people.mjs`, `live-browser.mjs`, `between.mjs` | what the live tests share: copies behind a load balancer, people who type, the website's own live connection, and something between Write and Postgres that can break |
| `stand-ins.mjs` | stands in for Accounts, Ting, Contacts, Organizations, Postmark and Deepgram |
| `lib.sh` | what the scripts share |

## How it works

There are two images. The [backend](../../Dockerfile) is one program, with three commands:

- `write-api serve` answers requests. It never changes the tables; until they are new enough, `/readyz` says 503.
- `write-api migrate` brings the tables up to date. It runs once before an update and only adds things.
- `write-api move-data --from <folder>` copies an old server's uploaded files into the bucket (below).

The [converter](../converter/Dockerfile) is a program of its own, because it opens files from people. It has Pandoc,
LibreOffice, Poppler and ffmpeg, and it has no secrets, no database and no way out of the cluster. The backend sends it
a file and one of seven fixed operations, and gets the result back. Around each program it starts there is one more box
([`crates/confine`](../../crates/confine/src/lib.rs)): no network, no other files, no other processes.

**Where things are**

| What | Where |
| --- | --- |
| Docs, comments, sharing, voice comments, waiting tings and emails | Postgres |
| Pictures and original files | an S3 bucket, named as in the column `assets.path` |
| Files of docs that were deleted for good | on a list in Postgres (`files_to_delete`) until they are gone |
| Who has a doc open and their cursors, tickets, page notifications | unlogged tables in Postgres |
| Signing keys of Accounts, open docs | memory, as copies of something stored elsewhere |

**Work that runs by the clock** takes each ting, email or file from its table with a lease of a minute
(`crates/write-api/src/timed.rs`), and no transaction is open while it asks somebody else. So nothing is sent twice when
a copy stops, and the copies share the work.

**Stopping** (`SIGTERM`): `/readyz` says 503 and nothing new is taken from the lists. Requests are answered for five more
seconds, then the running ones and the message being sent are finished, 25 seconds at most.

## Run it

Docker and openssl are needed. Node is only needed to start one of the live tests by itself. The scripts use no port of
your computer and remove everything they started. Without an image they build it.

```sh
docker build -t silicon-write:test . && deploy/pods/test.sh silicon-write:test   # everything; takes the converter from CONVERTER_IMAGE
deploy/pods/restart.sh          # or one part of it
deploy/pods/move-data-test.sh
deploy/pods/box-tests.sh        # the box around the converters; not part of test.sh
```

GitHub runs all of them, and the Rust tests, when a pull request or a push to `main` changes the backend
([`pod.yml`](../../.github/workflows/pod.yml)).

## Settings

[`.env.example`](../../.env.example) lists all of them.

## Moving to pods

The order matters, because rows name files:

| | Step | `WRITE_DATABASE_URL` |
| --- | --- | --- |
| 1 | Make the bucket, and an **empty** new database | |
| 2 | A first copy of the files, while the old server runs: `write-api move-data --from <the old WRITE_DATA_DIR>` | the **old** one, which is only read |
| 3 | **Stop the old backend** (its service `write-api`). Only it writes to the database and the folder. The website and the command line can stay as they are; they show an error meanwhile | |
| 4 | Copy Postgres into the empty database. Not after `migrate`, or the tables exist already | from the old one into the new one |
| 5 | `write-api migrate` | the **new** one |
| 6 | `write-api move-data` again: it copies what came since step 2, and compares everything | the **new** one |
| 7 | `write-api check-docs`: every doc loads completely from its stored changes. It only reads, and prints only numbers | the **new** one |
| 8 | Start the pods | the **new** one |

When step 7 ends with 1, look at the docs it found (`--list` names their ids) **before people come back**: search may still know
words that such a doc no longer shows, and the next change of the doc replaces them. `check-docs.mjs` tests the command.

`move-data` only reads the old folder and the database, and never replaces a file in the bucket, so it can run as often
as you like. It stops with an error at the first difference, when the database names no files at all, and when files
have no row or rows have no file. If you looked at those and they are fine, say how many: `--known-extra`,
`--known-missing`. A file whose doc was deleted for good between the two copies stays in the bucket. The last line counts
these (`only_in_bucket`); nothing is deleted. `move-data-test.sh` goes through these steps.

The old server keeps its data and can go on if the pods don't work, but what was written in the pods until then is not
there.

For the tool that copies Postgres: today version 16, in pods 18; no extensions, one database user, no row rules. Voice comments are in the
database as bytes, so a few rows are large (up to 58 MB).

**Keys:** Write encrypts nothing that it stores, so no key has to move. `WRITE_TICKET_SECRET` may be a new one: open
editors ask for a new ticket.

**What a copy does by itself after it starts**, important for a practice copy with real data. `practice_stand_ins` in
[`pod.yaml`](../pod.yaml) names every way out:

| It | In a practice copy |
| --- | --- |
| sends waiting tings, adds missing kinds of tings to Ting's list, and registers accounts with Ting | another address in `SILICON_TING_BACKEND_URL` |
| sends waiting invitation emails | Postmark's test token in `WRITE_POSTMARK_TOKEN` |
| deletes the files on the list `files_to_delete` from its bucket | its own bucket |

When people use it, it also asks Accounts, Contacts and Organizations, and sends voice comments to Deepgram.

**Rights to the bucket** come from Pod Identity: read, write, delete, and list. Without the right to list, S3 says "not
allowed" instead of "not there" for a file that is missing. When the rights are missing for a moment, Write answers "try
again" (503); no upload counts as done and no file as lost.

## Things that surprise people

- After a hard kill (not `SIGTERM`), at most the one email that was being sent may be sent twice: Postmark can't tell
  that it had it before. A ting may be sent to Ting twice too, and Ting ignores the second one because of its key.
- The box needs Linux 5.19 or newer with Landlock switched on (`cat /sys/kernel/security/lsm` must name it). Without it
  the converter says so loudly in its log and converts nothing; everything else in Write works.
- The converter works on one file at a time and says 503 to the others, and the backend asks again for a minute.
- `/tmp` counts as memory. The converter needs up to 1 GB of it, the backend none.
- A stop during a long conversion (more than 25 seconds) ends that request with an error.
