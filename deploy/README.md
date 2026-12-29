# deploy: how Write is put on its servers

Last updated: 2026-12-26

## What this is

The scripts and records for putting Write's backend on AWS, plus notes on DNS, backups, and releasing the command line.
Nothing here runs by itself: merging to `main` changes no server and no website.

| File | What it does |
| --- | --- |
| `live/` | Write's part of the server it runs on today. Start with [live/README.md](live/README.md). |
| `package.py` | packs a committed revision, the Linux backend and the converters into one archive with checksums |
| `install.py` | checks that archive and installs it, after a backup. Made for the previous server. |
| `bootstrap.sh` | installs Postgres, LibreOffice, Pandoc and the other programs on a new server. Made for the previous server. |
| `converter.py` | runs Pandoc, LibreOffice and the others shut off from the network and the app's secrets |
| `backup.py` | saves the database and the uploaded files as they were at one moment, and uploads them |
| `dns.py` | shows, and with `--apply` makes, Write's DNS records. It keeps all other records. |
| `stack.json` | the AWS template of the previous server. Its backup bucket is still in use. |
| `pod.yaml`, `pods/`, `converter/` | the backend in pods. Not live yet. Start with [pods/README.md](pods/README.md). |
| `production.json`, `*-release-*.json`, `verification-*.json` | records of what was released and checked. Don't edit old ones. |
| `CLI-RELEASE.md` | how the `write` command line is published in Silicon Apps |

Test the scripts with `python3 -m unittest discover -s deploy -p 'test_*.py'`. It needs no server.

## Where Write runs

Silicon Write is deployed at <https://write.teamofsilicons.com>. The API is at
<https://backend.write.teamofsilicons.com>. See `production.json` for deployed revisions and verification,
and `identity-release-20261017.json` for Accounts, Ting and the published CLI receipts.

**The API moved on 2026-12-25** to a server it shares with other apps. [live/README.md](live/README.md) describes its
setup there. `stack.json`, `install.py` and the release steps below were written for the previous server, which only
ran Write and no longer exists. Do not run `install.py` on the shared server.

## Pieces

- **The service**: one process on one ARM64 EC2 instance (live rooms are in memory), PostgreSQL 16, and persistent
  uploaded files. Caddy terminates TLS and proxies HTTP and WebSockets to the loopback API. `stack.json` defined the
  previous server; `install.py` installed immutable, checksum-verified releases and systemd services on it.
  Administration uses SSM.
- **The web editor** (`web/`): Vercel project `silicon-write-web`, at `https://write.teamofsilicons.com`, with
  `APP_ID=write`, `APP_SECRET`, `SESSION_SECRET`, `SILICON_WRITE_URL=https://write.teamofsilicons.com`. The
  backends of Write and Accounts are the defaults in `web/lib/endpoints.ts`.
- **The CLI** (`write`): version 0.2.0 published in Silicon Apps for Linux x86_64, aarch64, i686 and armv7hf, macOS
  aarch64 and Windows x86_64.

## Service settings

| Setting | Production value |
| --- | --- |
| `WRITE_DEEPGRAM_API_KEY` | Waveform production Deepgram credential, copied securely into Write runtime Secrets Manager; never sent to the browser |
| `WRITE_FFMPEG` | `/opt/silicon-write/current/converters/ffmpeg` (sandboxed audio decoding) |
| `WRITE_DATABASE_URL` | the Postgres URL |
| `WRITE_APP_SECRET` | the `write` app's secret (`~/.silicon-release/accounts-apps/write/app-secret` on the release machine) |
| `WRITE_TICKET_SECRET` | 48+ random bytes (`openssl rand -base64 48`) |
| `SILICON_WRITE_BACKEND_URL` | `https://backend.write.teamofsilicons.com` |
| `SILICON_WRITE_URL` | `https://write.teamofsilicons.com` |
| `SILICON_ACCOUNTS_BACKEND_URL` | `https://backend.accounts.teamofsilicons.com` (the default) |
| `SILICON_TING_BACKEND_URL` | `https://backend.ting.teamofsilicons.com` |
| `WRITE_POSTMARK_TOKEN`, `WRITE_MAIL_FROM` | for invitation emails (a Postmark sender for write@teamofsilicons.com) |
| `WRITE_ACCOUNTS_WEBHOOK_SECRET` | from `silicon-accounts app webhook` once the webhook is set to `https://backend.write.teamofsilicons.com/v1/webhooks/accounts` |

Install `ffmpeg` on existing hosts before upgrading to voice comments. Local tests may set
`WRITE_ENVIRONMENT=development`, `WRITE_DEEPGRAM_URL=http://127.0.0.1:4373/listen` and
`WRITE_DEEPGRAM_API_KEY=local-test` with `node e2e/deepgram-stub.mjs`; production ignores URL overrides.

The API uses the wrappers installed under `/opt/silicon-write/current/converters`. Each converter runs in a
Bubblewrap network/PID/mount namespace with a cleared environment, read-only runtime files, and only its temporary
working directory writable. LibreOffice requires its public configuration and user/group databases inside that
sandbox. Conversions are serialized and capped at 2 GiB address space and 512 MiB output; the API imposes a timeout.
The application service itself retains network access for Accounts, Ting and Postmark.

## Identity and DNS

1. Silicon Accounts (done 2026-10-17): the app `write` exists (owner c:saket) with Google, Apple and email sign-in,
   device flow and public client on, redirect `https://write.teamofsilicons.com/auth/callback`, and optional email.
   Its active Accounts webhook points to `/v1/webhooks/accounts` on the API origin.
2. Silicon Ting 0.4: the API checks the public catalog and registers missing definitions from
   `crates/write-api/src/ting/types.json` using `types.manage`. Account notifications use `write.mentionReceived`,
   `write.commentCreated`, `write.commentReplied`, `write.suggestionCreated`, `write.threadResolved`, and
   `write.docShared`; `write.documentChanged` is a content-free live-session hint. Sending uses App verification
   with `tings.send`; recipient enrollment uses User verification with `subscriptions.register`. Apply migration
   `0009_ting_sessions.sql` and reconcile any uncertain legacy outbox requests before resending. See
   [the integration/rollout guide](../docs/ting.md). The local integration checks are not production delivery evidence.

3. Namecheap DNS: `write` CNAME points to `7365698a83a53afa.vercel-dns-017.com`; `backend.write` A points to the
   shared server.
   `dns.py` defaults to a dry run, snapshots the zone privately, preserves unrelated records and mail mode,
   and checks for changes immediately before applying. DNS changes must use the current verified provider targets.
4. The shared Postmark server token is valid. The configured sender is `Silicon Write <write@teamofsilicons.com>`;
   sender-domain authorization and invitation delivery remain unverified. No test email was sent.

## Releasing the API

These steps are for the previous server. They need changes before the next release to the shared one. Two are certain:
`write-api` no longer changes the database at its start, so `write-api migrate` must run before it; and it keeps uploaded
files in a bucket, so [their move](pods/README.md#moving-to-pods) comes first.

1. Verify `aws sts get-caller-identity --profile silicon-production`; the deployment account is `234951665042`.
   Specify `--region us-east-2` for all infrastructure commands.
2. Run the relevant code tests and `python3 -m unittest discover -s deploy -p 'test_*.py'`.
   Build with `cargo zigbuild --locked --release --target aarch64-unknown-linux-gnu.2.34 -p write-api`.
   Ensure Zig is on PATH; the local default target is not the production host architecture.
3. Commit tracked changes. Place verified upstream artifacts in the private `.dev/production` directory, then run
   `python3 deploy/package.py`. It verifies pinned Pandoc and Caddy checksums, records every bundled file hash, and
   produces `<full-revision>.tar.gz` plus `release.json`. It refuses uncommitted tracked changes.
4. Upload the archive to the private production bucket's `releases/` prefix and wait for completion. Through SSM,
   download it, verify the archive SHA-256 **before extracting the installer**, and run `install.py` with the exact
   revision, digest, runtime secret ARN, bucket and region. The installer also verifies every bundled file.
5. Verify public HTTPS readiness, signed-in document operations, live WebSocket persistence, and Word/PDF conversion.
   Local unit tests and a sign-in page alone do not establish production completion.

On the previous server, runtime configuration was fetched from Secrets Manager
`silicon-write/production/runtime` into a root-readable environment file. Never commit secrets or put them into SSM
command text. The installed revision and previous release are recorded in `/etc/silicon-write/deployed.json`.
Source history is also backed up as a private Git bundle in the production bucket.

## Backups and recovery

The previous server got 2 GiB of persistent swap on 2026-11-10, after a predeployment backup exhausted RAM. The
database recovered and subsequent backups completed; the Ting
[release receipt](verification-ting-sessions-20261110.json) records the incident and verification.

`silicon-write-backup.timer` runs hourly. `backup.py` takes a PostgreSQL snapshot while briefly holding locks that
keep document/asset references consistent with the file archive, then uploads both checksummed files and a receipt
to `silicon-write-production-backups-qgkxwl8wkwl0/backups/`. The private bucket is encrypted and versioned with
14-day backup retention; completed local backups are retained for three days. The host can write backups but cannot
read them back; recovery uses the deployment role. Backup object access is not public.

An upgrade first creates a predeployment database/files backup and copies the current configuration. It retains the
previous immutable release. If readiness fails, the installer stops the failed service and retains those artifacts;
it does not automatically roll back database migrations. Inspect schema compatibility before switching the `current`
symlink back. Restore a downloaded backup into an isolated database first, verify both SHA-256 values and referenced
asset files, and only perform a production data restore as a separately planned recovery operation.

The release verification restored a backup downloaded from S3 into a temporary database and checked its asset files.
See the production receipt for the exact backup, document/asset counts and scope of verification.
