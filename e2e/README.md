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
| `api/*.test.mjs` | the tests: library, content, formats, live editing, uploads, comments, versions, sharing, notifications |
| `api/cross-site.test.mjs` | checks that calls from other websites are safe: a sign-in cookie gets nothing from the backend, the backend never allows or sets cookies, and other sites can't read the website's answers |
| `lib/stack.mjs` | makes accounts, signs them in and calls the backend |
| `ting-stub.mjs` | stands in for Silicon Ting and keeps what it was sent, so tests can read it |
| `deepgram-stub.mjs` | stands in for Deepgram in voice-comment tests |
| `test_interface_contract.py` | checks that `docs/openapi.json` lists exactly the backend's routes |

## Run it

GitHub can run all of this, in the jobs "End to end" and "Python" of [`ci.yml`](../.github/workflows/ci.yml). You start
that by hand ([how](../README.md#on-github)); the full run happens once, before anything goes live.

On your own computer, start the local Accounts stack, the Ting stand-in, the backend and the website first
([main README](../README.md#running-it-locally)). Then, from the repo folder:

```sh
. scripts/dev-env.sh
node --test e2e/api/*.test.mjs          # everything
node --test e2e/api/live.test.mjs       # one file
python3 -m unittest discover -s e2e     # the route list; needs nothing running
```

## Settings and addresses

The addresses are at the top of `lib/stack.mjs`, all on this computer. `ACCOUNTS_CLI` is the path to the
`silicon-accounts` program, and `WRITE_TEST_APPS` the file with the local apps' secrets.

Some tests look into the database with `psql`. They look for it in Homebrew's folder; anywhere else, set `WRITE_PSQL`
and `WRITE_TEST_PSQL` to its path.

## Where data is kept

In the local databases of the stack. Every test makes its own accounts and docs and leaves them there.

## Things that surprise people

- Without Pandoc and LibreOffice, tests that open or download files in other formats fail.
- The website must run too, on `localhost:4370`: tests with pictures read them back through it, and
  `api/cross-site.test.mjs` signs in on it.
- Some tests are skipped unless you ask for them: `WRITE_E2E_SLOW=1` runs one that waits 11 minutes, and
  `WRITE_INTEGRATION_FIXTURES=1` and `WRITE_TEST_INTEGRATIONS` run four that need Silicon Contacts and Silicon
  Organizations on this computer. GitHub skips these too.
- Never point these tests at the live backend: they make accounts and docs.
