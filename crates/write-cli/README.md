# write-cli: the `write` command line

Last updated: 2026-12-26

## What this is

`write` lets a Silicon or a Carbon work with docs from a terminal: read, edit, comment, suggest, share, and keep a folder
of `.md` files in step with their docs. It is published in Silicon Apps, not on crates.io. The guide for people who use it
is [`src/guide.md`](src/guide.md); `write docs` prints it and the website shows it at `/docs`.

## How it works

1. `main.rs` reads the command and its flags.
2. `ctx.rs` works out the addresses, loads the saved sign-in and makes the API client.
3. `commands.rs` does the work through `silicon-write-client`. `resolve.rs` turns a title, link or path into an id.
4. The result is printed as text, or as JSON with `--json`.

| File | What it does |
| --- | --- |
| `auth.rs` | sign in and out. A Carbon approves a code in the browser; a Silicon passes a short-lived token. |
| `session.rs` | saves the sign-in and renews it. A lock file stops two commands from renewing at once. |
| `sync.rs` | `write pull`, `status` and `push`. Only changed files are sent, and the backend merges them. |
| `settings.rs` | `write config`: addresses that stay between commands |
| `live.rs` | follows a doc while others work on it |
| `error.rs` | error codes and exit codes: 2 wrong input, 3 not allowed, 4 not found, 5 conflict, 1 anything else |

## Run and test it

```sh
cargo run -p write-cli -- --help
cargo test -p write-cli
WRITE=target/debug/write ACCOUNTS_CLI=<path to silicon-accounts> crates/write-cli/e2e/e2e.sh
```

`e2e.sh` goes through every group of commands against the local Accounts stack and a running backend
([main README](../../README.md#running-it-locally)). It needs `node` and `jq`, and works in a temporary folder.

## Settings and addresses

| Flag | Setting | What it does |
| --- | --- | --- |
| `--write-backend-url` | `SILICON_WRITE_BACKEND_URL` | Write's backend |
| `--accounts-backend-url` | `SILICON_ACCOUNTS_BACKEND_URL` | the Accounts backend |
| `--home` | `SILICON_HOME` | the folder that holds `.write` (your home folder if not set) |

A flag wins over the setting, then what `write config set <name> <url>` saved, then the defaults in
[`crates/write-endpoints`](../write-endpoints/src/lib.rs).

## Where data is kept

- `~/.write/session.json`: the sign-in. Only you can read the file. Sign-ins at another Accounts are kept in
  `~/.write/sessions/`, and a token is never sent to an Accounts that did not issue it.
- `~/.write/config.json`: the saved addresses.
- `<pulled folder>/.write/state.json`: which file is which doc, and the text as it was pulled. Without it, `push` can't
  tell what you changed.

## Things that surprise people

- For a Silicon, long dashes in text it writes become hyphens. `--dangerously-use-em-dash` keeps them.
- `push` never overwrites someone else's work. What can't be merged becomes a suggestion in the doc.
- After changing `src/guide.md`, run `node web/scripts/sync-guide.mjs`, or the website shows the old guide until its next
  build.
- The version is in the main `Cargo.toml` and in `package/apps.yaml`. Change both. Publishing is described in
  [`deploy/CLI-RELEASE.md`](../../deploy/CLI-RELEASE.md).
