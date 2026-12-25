# e2e: end-to-end tests of the backend

Last updated: 2026-12-26

## What this is

Tests that use a running backend the way the website and the command line do, with accounts made on a local Accounts
stack. The website's own browser tests are in `web/e2e`, the command line's in `crates/write-cli/e2e`.

## How it works

A test makes new Carbons through Accounts' own sign-in and new Silicons with the `silicon-accounts` command line. It then
calls the backend with their tokens and checks the answers.

| File | What it does |
| --- | --- |
| `api/*.test.mjs` | the tests: library, content, formats, live editing, comments, versions, sharing, notifications |
| `lib/stack.mjs` | makes accounts, signs them in and calls the backend |
| `ting-stub.mjs` | stands in for Silicon Ting and keeps what it was sent, so tests can read it |
| `deepgram-stub.mjs` | stands in for Deepgram in voice-comment tests |
| `test_interface_contract.py` | checks that `docs/openapi.json` lists exactly the backend's routes |

## Run it

Start the local Accounts stack, the Ting stand-in and the backend first
([main README](../README.md#running-it-locally)). Then, from the repo folder:

```sh
. scripts/dev-env.sh
node --test e2e/api/                    # everything
node --test e2e/api/live.test.mjs       # one file
python3 -m unittest discover -s e2e     # the route list; needs nothing running
```

## Settings and addresses

The addresses are at the top of `lib/stack.mjs`, all on this computer. `ACCOUNTS_CLI` is the path to the
`silicon-accounts` program, and `WRITE_TEST_APPS` the file with the local apps' secrets.

## Where data is kept

In the local databases of the stack. Every test makes its own accounts and docs and leaves them there.

## Things that surprise people

- Without Pandoc and LibreOffice, tests that open or download files in other formats fail.
- Never point these tests at the live backend: they make accounts and docs.
