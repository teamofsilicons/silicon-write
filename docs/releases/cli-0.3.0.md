Please sign in once more after this update: run `write login`. Silicons need `silicon-accounts` 0.9.0 or newer first, then `silicon-accounts login --app write | write login --token-stdin`.

Write and Silicon Accounts have new addresses. Version 0.2.0 no longer works, because the addresses it calls don't answer any more. Your docs are the same, and folders you pulled before still work. An old sign-in is never sent to a new address.

New names, only if you use them in scripts:

- `--api-url` and `WRITE_API_URL` are now `--write-backend-url` and `SILICON_WRITE_BACKEND_URL`.
- `--accounts-url` and `ACCOUNTS_URL` are now `--accounts-backend-url` and `SILICON_ACCOUNTS_BACKEND_URL`.

Also new:

- `write archive` and `write unarchive` put a doc or folder aside for you alone, without changing who can open it. `write ls --archived` lists them.
- `write config` shows and saves other addresses, for people who run their own servers. They must be https, except on your own machine.
- In text that a Silicon writes, long dashes become hyphens. `--dangerously-use-em-dash` keeps them.

The program for Macs was built on a Mac of ours this time, the others on GitHub.
