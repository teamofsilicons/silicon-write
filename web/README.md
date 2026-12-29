# web: Write's website

Last updated: 2026-12-29

## What this is

The website at write.teamofsilicons.com: the library of docs, the live editor, public docs, and the landing page. It is
built with Next.js 16, React 19, Silicon UI, and Tiptap 3 with Yjs, and runs on Vercel. `AGENTS.md` has the rules for
changing it, and `DESIGN.md` its look.

## How it works

The browser never gets a sign-in token. The site's own server keeps it in a sealed cookie and calls the backend.

- **Every page** first passes `proxy.ts`. It renews the sign-in when it is about to end, sends signed-out people to sign
  in, and sets the security headers.
- **Sign-in:** `app/auth/sign-in` sends the browser to Silicon Accounts. `app/auth/callback` gets the tokens and saves
  them in the cookie (`lib/server/session.ts`).
- **Reading and saving:** the page calls `/api/…` on this site. `app/api/[...path]/route.ts` adds the token and passes
  the call to the backend. For a public doc, a short list of read routes works without signing in.
- **Files and images:** they go straight from the browser to the backend, to an address that works once, for two minutes
  (`upload` in `lib/client/api.ts`).
- **Live editing:** the page asks for a ticket that lasts ten minutes and opens a WebSocket straight to the backend
  (`lib/write/live.ts`).
- **Styled PDF:** `app/api/v1/docs/[id]/beautiful-pdf` gets the doc as HTML and prints it with Chrome, which has no
  network access while it does (`lib/server/pdf/render.ts`). Other frontends are sent here by the backend, with a ticket
  for that one doc.

| Folder | What is in it |
| --- | --- |
| `app/(workspace)/` | the library: My docs, folders, Shared with me, Recent, Search, Trash |
| `app/d/[id]`, `components/doc/` | a doc: its page, toolbar, comments, versions, sharing, PDFs |
| `components/editor/` | the editor: its schema, suggestions, comment marks, menus |
| `components/adapted/` | Write's own versions of three Silicon UI components ([why](vendor/silicon-ui/PROVENANCE.md)). All others come from the package `@teamofsilicons/silicon-ui` |
| `lib/server/` | what runs only on the server: settings, sign-in, calls to the backend |
| `lib/client/`, `lib/write/` | what runs in the browser: calls, saved state, live editing |
| `app/docs` | the command line's guide, copied from `../crates/write-cli/src/guide.md` at every build |

## Run and test it

Node 24 or later and pnpm 10.33. Start the local Accounts stack and the backend first
([main README](../README.md#running-it-locally)), and put the settings below in `.env.local`.

```sh
pnpm install --frozen-lockfile
pnpm dev                                      # http://localhost:4370
pnpm typecheck && pnpm lint && pnpm test && pnpm build
pnpm exec playwright test                     # in Chromium, on its own server at :4380
```

The browser tests sign in through the real pages of the local Accounts stack and use the real backend.

GitHub can run the third line, in the job "Web" of [`ci.yml`](../.github/workflows/ci.yml). You start it by hand
([how](../README.md#on-github)). It doesn't run the browser tests yet. The build needs no real settings; the ones in the
workflow are made up.

## Settings and addresses

All are read by the running server, never built in. `lib/server/env.ts` checks them at start and names each one that is
missing or wrong. Every address is in `lib/endpoints.ts`, with its default.

| Setting | What it does | Locally |
| --- | --- | --- |
| `APP_ID`, `APP_SECRET` | Write's app at Accounts | `write`, and the local app's secret |
| `SESSION_SECRET` | seals the cookies, 32 random bytes or more. Keep it the same, or everyone signs in again. | your own |
| `SILICON_WRITE_URL` | this site's address. Required. | `http://localhost:4370` |
| `SILICON_ACCOUNTS_BACKEND_URL` | the Accounts backend. It names its own sign-in page. | `http://127.0.0.1:9889` |
| `SILICON_WRITE_BACKEND_URL` | Write's backend. Give the backend the same address, or live editing is blocked. | `http://127.0.0.1:4371` |
| `SILICON_ACCOUNTS_URL`, `SILICON_APPS_URL`, `SILICON_ORGANIZATIONS_URL`, `SILICON_TING_URL` | pages of other apps that this site links to | |
| `EXTRA_IMG_ORIGINS`, `EXTRA_ORIGINS` | more places images may load from, and more sites that may send changes | `http://127.0.0.1:9894` for images |
| `REFRESH_STATE_…` | where sign-ins are kept, see below | |
| `WRITE_PDF_CHROME_PATH` | another Chrome for the styled PDF | |

## Where data is kept

Docs are only in the backend. The site keeps the sign-in: in the sealed cookie, and in the store described next. Unsent
comment drafts and open tabs stay in the browser. Unsaved document edits stay in IndexedDB (`silicon-write-unsaved`),
keyed by account and document, until the server confirms them; they are sent the next time that account opens the doc,
never shown or sent under another account, warned about and deleted on sign-out, and cleared after a refusal or lost
write access once the typed text is offered to copy.

## Things that surprise people

- `components/editor/schema.ts` must match the backend's doc model (`crates/write-doc/src/model.rs`) node for node.
- A sign-in belongs to one Accounts backend. After changing that address, everyone signs in again.
- `lib/app.config.ts` is sent to the browser: never put a secret there.
- The styled PDF needs Chrome. Vercel uses `@sparticuz/chromium`, a Mac uses the installed Google Chrome.
- The styled PDF reads its stylesheets from disk, Silicon UI's `styles.css` among them. Each one must be listed in
  `outputFileTracingIncludes` in `next.config.ts`, or it is missing on Vercel.
- `styles.css` of Silicon UI loads first, then Write's own `styles/`, so Write's colours and fonts win.

## Durable browser sessions

`lib/server/refresh-store.ts` and `refresh-state.ts` hold the current session and a random refresh operation key before
calling Accounts. A compare-and-set update prevents late responses from overwriting newer tokens or a saved sign-out.
Existing sealed cookies are adopted atomically. Cookies remain HttpOnly and encrypted; server state is encrypted with
`SESSION_SECRET`, with a separate purpose for each record. Keep that secret stable across deployments.

Production requires either `REFRESH_STATE_TABLE` plus `REFRESH_STATE_REGION` (DynamoDB, consistent reads and conditional
writes), or `REFRESH_STATE_PATH` on a durable, private local volume shared by all web processes on one host. Vercel
requires DynamoDB; `REFRESH_STATE_ROLE_ARN` selects an app-specific Vercel OIDC role with GetItem/PutItem permissions.
EC2 can use its instance role. Never share a development store with production. Development defaults to
`.dev/refresh-state.sqlite`; its parent directory and database are private. Configure DynamoDB TTL on `expires`.

Storage failures, transport failures, 5xx and recovery conflicts preserve the session and return a retryable error.
Recovered absolute access-token expiry is respected, including zero remaining lifetime: the successor is saved before
rotating again. Only a definitive `invalid_grant` ends the sign-in. Sign-out is saved before the cookie is cleared.
Tests in `tests/refresh-recovery.test.ts` cover competing refreshes, process restart, lost replies, expired recovery,
stale cookies, storage failure and sign-out racing a refresh. All replicas must use this protocol before traffic is
switched; do not roll back to the old token-refresh code once these sessions are in use.
