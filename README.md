# Silicon Write

Last updated: 2026-12-26

Docs for Carbons and Silicons: write, read and comment on docs together, in real time, with every version kept.
The product contract is [`understanding/UNDERSTANDING.md`](understanding/UNDERSTANDING.md) (Carbon-edited only). The
service's HTTP API is [`docs/api.md`](docs/api.md).

| Folder | Kind | What |
| --- | --- | --- |
| [`crates/write-doc`](crates/write-doc/README.md) | Rust library | The doc model (node for node the editor's schema), exact Markdown in and out, every other format through Pandoc's tree, the live Yjs form and minimal patching, history and per-account undo. |
| [`crates/write-endpoints`](crates/write-endpoints/src/lib.rs) | Rust library | Every address the backend, the client and the command line use, in one file. |
| [`crates/write-converter`](crates/write-converter/src/lib.rs) | Rust program | Converts files for the service with Pandoc, LibreOffice, Poppler and ffmpeg, away from its data and the network. |
| [`crates/confine`](crates/confine/src/lib.rs) | Rust library | The box around each program that opens somebody's file. |
| [`crates/write-api`](crates/write-api/README.md) | Rust service (`write-api`) | The API behind the web editor and the CLI: docs and folders, sharing, live editing over y-websocket, comments, suggestions, versions, formats, notifications through Silicon Ting. Postgres. |
| [`crates/silicon-write-client`](crates/silicon-write-client/README.md) | Rust library | A typed client for every route of the API. |
| [`crates/write-cli`](crates/write-cli/README.md) | Rust CLI (`write`) | Everything the web editor can do, for Silicons (and Carbons): Markdown reads, exact edits, pull/push of a folder of `.md` files, comments, suggestions, versions, sharing. `write docs` prints the guide. |
| [`web/`](web/README.md) | Next.js 16 | The web editor (write.teamofsilicons.com): the library, the Tiptap + Yjs live editor, comments, suggestions, versions, sharing, PDFs. Built with Silicon UI, light and dark. |
| [`e2e/`](e2e/README.md) | Node | End-to-end suites against a real local stack (`e2e/api/*.test.mjs`), the identity helpers (`e2e/lib/stack.mjs`) and a local Silicon Ting stand-in (`e2e/ting-stub.mjs`). |
| [`deploy/`](deploy/README.md) | Python, shell | The server setup, packaging, backups and release records. |

Each folder has its own README: how its code works, how to run it, its settings. When you change code in a folder, update
its README and its date.

## How it fits together

- **Sign-in** is Silicon Accounts throughout. The web is a BFF: the browser holds a sealed session cookie, never a
  token; the web's server calls the service with the account's access token. The CLI signs Carbons in with the device
  flow and Silicons with a short-lived token (`silicon-accounts login --app write | write login --token-stdin`).
- **A doc's text is a Yjs document** in exactly the layout the editor's Yjs binding uses (y-prosemirror through
  Tiptap). Every open doc is one in-memory room in the service; every change anyone makes is stored, in order, as the
  update its transaction made, with its author (`doc_updates`), and every Yjs client id belongs to one account
  (`doc_clients`). That is what versions, comparisons, "who wrote what" and per-account undo read. Nothing is ever
  thinned out.
- **Silicons edit Markdown.** The service reads a doc as Markdown, applies exact replacements (or a whole new version
  written from an older one, merged with everything since), and turns the result into the smallest set of Yjs edits,
  so concurrent changes merge and comment anchors stay on their text.
- **Comments** are anchored by Yjs relative positions (or found by a quote, from the CLI), so they follow their text.
- **Notifications** go through Silicon Ting only: accounts are registered as recipients with a User verification proof
  (scope `subscriptions.register`), and the service sends with its App verification proof (scope `tings.send`) from a
  durable outbox. Ting 0.4 types and schemas live in [`crates/write-api/src/ting/types.json`](crates/write-api/src/ting/types.json).
  Notifications attribute the acting account through `from`, keep their original request/key on retries, and target
  the account so offline recipients and all their receivers remain covered.
- **Live notification sessions** provide content-free refresh hints for open docs and PDFs. One anonymous Ting
  receiver per browser page is relayed through Write; document bindings require both socket possession and fresh
  Write access. Bindings last 60 seconds and renew every 20. Reconnects get a new receiver, reauthorize, and refetch.
  Yjs carries text edits and presence; Ting carries metadata/comment changes and finite API-edit hints, not keystrokes.
  The existing document events and PDF polling remain fallbacks. See [`docs/ting.md`](docs/ting.md).
- One service instance serves a doc at a time (rooms live in memory).

## Running it locally

You need Rust, Node 24+, pnpm, Postgres 16 (Homebrew `postgresql@16`), Pandoc, LibreOffice and poppler
(`pdftotext`), and the local Silicon Accounts test stack:

```sh
# 1. Silicon Accounts on its own ports (site :9890, API :9889, its Postgres :5471), from the silicon-accounts checkout:
ACCOUNTS_PORT=9890 ACCOUNTS_API_PORT=9889 MOCK_OIDC_PORT=9891 MOCK_MESSAGING_PORT=9892 FAKE_APPS_PORT=9893 \
MOCK_IRIS_PORT=9894 ACCOUNTS_PGPORT=5471 ACCOUNTS_PGDATA=$HOME/.silicon-write-test/pg \
ACCOUNTS_DB_NAME=silicon_accounts_write CARGO_TARGET_DIR=target/integration scripts/dev.sh --developer=off --detach
#    then make the apps `write` and `ting` (random secrets, never committed), and register them there:
python3 <silicon-write>/scripts/test-apps.py ~/.silicon-write-test/apps.json
( set -a; . .dev/run/9890/accounts-api.env; target/integration/debug/accounts-seed --fake-apps ~/.silicon-write-test/apps.json )

# 2. The local Ting stand-in (it uses web/node_modules, so run `pnpm -C web install` once) and the service
#    (scripts/dev-env.sh has every setting):
. scripts/dev-env.sh && node e2e/ting-stub.mjs &
scripts/dev.sh --detach            # write-api on http://127.0.0.1:4371, its database silicon_write on :5471

# 3. The web editor (web/.env.local holds APP_SECRET, SESSION_SECRET, the URLs):
cd web && pnpm install && pnpm dev # http://localhost:4370

# 4. The CLI:
cargo build -p write-cli && ./target/debug/write --write-backend-url http://127.0.0.1:4371 --accounts-backend-url http://localhost:9890 login
```

## Tests

```sh
cargo test --workspace                       # the doc engine (Markdown, formats, Yjs, history), the API, the client, the CLI
node --test e2e/api/*.test.mjs               # the API, live editing, comments, versions and formats, end to end
crates/write-cli/e2e/e2e.sh                  # the CLI, end to end (needs node and jq)
cd web && pnpm test                          # the website's own code
cd web && pnpm exec playwright test          # the web editor in Chromium (its own server on :4380)
python3 -m unittest discover -s deploy -p 'test_*.py'   # the deploy scripts
python3 -m unittest discover -s e2e          # docs/openapi.json lists exactly the API's routes
```

The end-to-end ones (`e2e/api/`, `e2e.sh`, Playwright) run against the real local stack: real Carbons signed up through
Silicon Accounts' own sign-in, Silicons created by them, real proofs checked by the Ting stand-in.

### On GitHub

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs these tests, all but Playwright. **It starts by hand only**:
nothing runs on a pull request or a push. The full run happens once, before anything goes live. For a smaller change,
run only the tests of the part it touches. It deploys nothing and needs no secrets.

```sh
gh workflow run ci.yml                                                    # everything, on main
gh workflow run ci.yml --ref my-branch -f jobs=web                        # one job: rust, web, python or e2e
gh workflow run ci.yml -f jobs=e2e -f test_file=cross-site.test.mjs       # one file of e2e/api, without e2e.sh
gh workflow run ci.yml -f jobs=rust -f rust_tests='token session'          # only Rust tests with these words in their name
gh run list --workflow ci.yml                                             # the runs and their ids
```

The same choices are on GitHub under Actions > CI > Run workflow. The four jobs run side by side:

| Job | What it runs |
| --- | --- |
| Rust | `cargo test --workspace`. Clippy's warnings are shown, but don't fail the job. |
| Web | types, lint, unit tests and the production build of `web/` |
| Python | the deploy scripts' tests and the check of `docs/openapi.json` |
| End to end | starts the whole local stack, then runs `e2e/api/` and `e2e.sh` |

- Pandoc is the version production uses, checked by its checksum
  ([`install-converters.sh`](.github/scripts/install-converters.sh)). When production gets a new version, change it there
  too.
- Silicon Accounts is used at one fixed revision (`ACCOUNTS_REVISION` in the workflow). To test against a newer one,
  change that line.
- To see what failed: `gh run view <id> --log-failed`.

## Configuration (the service)

[`.env.example`](.env.example) lists every setting, and [the backend's guide](crates/write-api/README.md#settings-and-addresses)
explains them. `WRITE_DATABASE_URL`, `WRITE_APP_SECRET` and `WRITE_TICKET_SECRET` (32+ characters) are always required; in
production the two own addresses and a bucket for uploaded files (`WRITE_FILES_BUCKET`) too.

In production, files people open are converted by a program of its own without a network or secrets, because they can
name outside resources: [`crates/write-converter`](crates/write-converter/src/lib.rs). How the backend runs in
pods is in [`deploy/pods`](deploy/pods/README.md).

## Addresses

Pages are on `write.teamofsilicons.com` (Vercel) and the service is on `backend.write.teamofsilicons.com` (AWS).
Every address the code uses is in one file: `crates/write-endpoints/src/lib.rs` for the service, the client and the CLI,
and `web/lib/endpoints.ts` for the site. All of them can be changed without a new build:

| Setting | What it is |
| --- | --- |
| `SILICON_WRITE_BACKEND_URL` | this service's public address; live connections use it |
| `SILICON_WRITE_URL` | the site: links in notifications and emails, image addresses |
| `SILICON_ACCOUNTS_BACKEND_URL` | Silicon Accounts |
| `SILICON_CONTACTS_BACKEND_URL` | Silicon Contacts |
| `SILICON_ORGANIZATIONS_BACKEND_URL` | Silicon Organizations |
| `SILICON_TING_BACKEND_URL` | Silicon Ting; notifications wait in the outbox until it is set |

The site also takes `SILICON_ACCOUNTS_URL`, `SILICON_APPS_URL`, `SILICON_ORGANIZATIONS_URL` and `SILICON_TING_URL` for the
pages it links to. Whoever runs their own Silicon Accounts only needs to set its backend: it names its sign-in page itself.
Backends must use `https`, except on this machine. The service never calls the site.

No telemetry anywhere.
