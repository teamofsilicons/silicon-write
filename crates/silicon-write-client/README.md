# silicon-write-client: the Rust library for Write's API

Last updated: 2026-12-26

## What this is

A typed async client with a method for each thing you can do in Write. The `write` command line is built on it. It is not
published on crates.io.

## How it works

```rust
let client = Client::new(DEFAULT_API_URL)?.with_token("<access token>");
client.edit(&doc.id, &[Edit::new("Monday", "Tuesday")], false).await?;
```

A call builds the request, adds the token and reads the answer. If the backend refuses the token (401) and the client was
given a `TokenProvider`, it asks the provider for a new token once and tries again. Public docs need no token.

| File | What it does |
| --- | --- |
| `src/client.rs` | the client and its methods, uploads and downloads |
| `src/types.rs` | docs, folders, comments and the rest, as Rust types |
| `src/events.rs` | follows a doc's event stream |
| `src/error.rs` | errors with the backend's own `code`, `message` and `hint` |
| `src/writing.rs` | turns long dashes into hyphens in text being written, only when asked to |

## Run the tests

```sh
cargo test -p silicon-write-client
```

They use a small stand-in for the backend and need nothing else.

## Settings, addresses and data

It reads no settings and stores nothing. The default address is `DEFAULT_API_URL`, which comes from
`crates/write-endpoints`; pass another one to `Client::new`. Only `https` is accepted, except on this computer. Tokens are Accounts access tokens issued to the app `write`.

## Things that surprise people

- The client keeps no sign-in. Saving and renewing tokens is the caller's job, through `TokenProvider`
  (`crates/write-cli/src/session.rs` is an example).
- A new route in the backend needs a new method here, or the command line can't use it.
