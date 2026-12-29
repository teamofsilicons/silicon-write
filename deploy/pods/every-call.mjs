// Makes every call the backend's own list (/openapi.json) names, in turn at copy 1 and copy 2:
//   - the normal case,
//   - without a sign-in,
//   - with somebody else's sign-in, where the call is about a doc, folder, comment or file,
//   - with wrong input, where it takes any.
// It fails when a call of the list is missing here, and at any 5xx. Live connections are tested in live-restart.mjs; here
// they are only asked without a valid ticket. Runs inside the test's network (lib.sh) and needs only Node.
import { createHmac } from "node:crypto";
import { readFileSync } from "node:fs";

const fixture = name => readFileSync(`/fixtures/formats/${name}`);
const made = new Set();
const problems = [];
let turn = 0;
let calls = 0;

async function call(method, path, { token, body, file, raw, headers = {} } = {}) {
  const copy = `copy-${1 + (turn++ % 2)}`;
  const sent = { ...headers, ...(token ? { authorization: `Bearer ${token}` } : {}) };
  let data;
  if (file) {
    data = new FormData();
    data.set(file.field ?? "file", new Blob([file.bytes]), file.name);
  } else if (raw !== undefined) {
    data = raw;
  } else if (body !== undefined) {
    sent["content-type"] = "application/json";
    data = JSON.stringify(body);
  }
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), 120_000);
  const answer = await fetch(`http://${copy}:8080${path}`, { method, headers: sent, body: data, redirect: "manual", signal: abort.signal });
  calls++;
  // A stream has no end: its start is enough.
  if (answer.headers.get("content-type")?.startsWith("text/event-stream")) {
    abort.abort();
    clearTimeout(timer);
    return { status: answer.status, body: null, text: "" };
  }
  const text = Buffer.from(await answer.arrayBuffer()).toString();
  clearTimeout(timer);
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {}
  return { status: answer.status, body: json ?? { location: answer.headers.get("location") }, text };
}
const standIn = async body => (await fetch("http://stand-ins:8080/_account", { method: "POST", body: JSON.stringify(body) })).json();

/**
 * One call of the list. `route` is as the list writes it; `path` is the real path.
 * options: ok (statuses of the normal case), body | file | raw, as (whose sign-in; null: works for everyone),
 * open (may answer 200 without a sign-in), other: false (somebody else may call it too), wrong (inputs that must be refused)
 */
async function check(route, path, { ok = [200], as = owner, open = false, other = true, wrong = [], headers, ...input } = {}) {
  const [method] = route.split(" ");
  made.add(route);
  const say = (what, answer) => problems.push(`${route} ${what}: ${answer.status} ${answer.text.slice(0, 200)}`);
  if (!open) {
    // A rejected upload may close before reading its body; these checks only need the auth headers.
    const authInput = { ...input, file: undefined };
    const nobody = await call(method, path, { ...authInput, headers });
    if (![401, 403, 404].includes(nobody.status)) say("without a sign-in", nobody);
    const forged = await call(method, path, { ...authInput, headers, token: `${stranger.token.slice(0, -12)}AAAAAAAAAAAA` });
    if (forged.status !== 401) say("with a forged sign-in", forged);
    if (other) {
      const somebody = await call(method, path, { ...input, headers, token: stranger.token });
      if (![403, 404].includes(somebody.status)) say("with somebody else's sign-in", somebody);
    }
  }
  for (const input of wrong) {
    const refused = await call(method, input.path ?? path, { headers, token: as?.token, ...input });
    if (refused.status < 400 || refused.status > 499) say(`with wrong input ${JSON.stringify(input.body ?? input.path ?? "").slice(0, 80)}`, refused);
  }
  const answer = await call(method, path, { ...input, headers, token: as?.token });
  if (!ok.includes(answer.status)) say("in the normal case", answer);
  return answer.body;
}
const notJson = { raw: "{", headers: { "content-type": "application/json" } };

const owner = await standIn({ id: "c:every_owner" });
const friend = await standIn({ id: "c:every_friend" });
const stranger = await standIn({ id: "c:every_stranger" });
const boss = await standIn({ id: "c:every_boss", org: "acme" });
for (const one of [owner, friend, stranger, boss]) await call("GET", "/v1/me", { token: one.token });
const free = { as: null, open: true, other: false };
const mine = { other: false };

// --- the service itself
await check("GET /healthz", "/healthz", free);
await check("GET /readyz", "/readyz", free);
const list = await check("GET /openapi.json", "/openapi.json", free);
await check("GET /v1/interface-api", "/v1/interface-api", free);
await check("GET /v1/me", "/v1/me", mine);

// --- people and organizations
await check("GET /v1/organizations", "/v1/organizations", mine);
await check("GET /v1/organizations/{id}/settings", "/v1/organizations/acme/settings", { as: boss });
await check("PUT /v1/organizations/{id}/settings", "/v1/organizations/acme/settings", {
  as: boss, body: { default_role: "viewer", members_can_share: true }, wrong: [{ body: { default_role: "king", members_can_share: true } }, { body: {} }, notJson],
});
await check("GET /v1/people", "/v1/people?q=every", mine);
await check("GET /v1/people/lookup", "/v1/people/lookup?q=c:every_friend", { ...mine, wrong: [{ path: "/v1/people/lookup?q=nobody" }, { path: "/v1/people/lookup?q=c:not_there" }] });
await check("PUT /v1/contacts/connection", "/v1/contacts/connection", { ...mine, body: { connected: true }, wrong: [{ body: { connected: "yes" } }, notJson] });
await check("GET /v1/contacts/connection", "/v1/contacts/connection", mine);
// The stranger has no Contacts connection, so these are refused for them.
await check("POST /v1/contacts", "/v1/contacts", { ok: [201], body: { id: "c:every_friend", name: "Friend", trust: 5 }, wrong: [{ body: { id: "c:every_friend", name: "", trust: 5 } }, { body: { id: "c:every_friend", name: "x", trust: 999 } }] });
await check("GET /v1/contacts/photos/{id}", `/v1/contacts/photos/${owner.uuid}`, { wrong: [{ path: "/v1/contacts/photos/not-a-number" }] });

// --- folders
const folder = (await check("POST /v1/folders", "/v1/folders", { ...mine, ok: [201], body: { name: "Folder" }, wrong: [{ body: {} }, { body: { name: "x", parent_id: "f_none" } }, notJson] })).id;
await check("GET /v1/folders", "/v1/folders", mine);
await check("GET /v1/folders/{id}", `/v1/folders/${folder}`, { wrong: [{ path: "/v1/folders/f_none" }] });
await check("PATCH /v1/folders/{id}", `/v1/folders/${folder}`, { body: { name: "Renamed 🗂" }, wrong: [{ body: { parent_id: folder } }, notJson] });
const folderMember = (await check("POST /v1/folders/{id}/sharing", `/v1/folders/${folder}/sharing`, { ok: [201], body: { to: "c:every_friend", role: "viewer" }, wrong: [{ body: { to: "c:every_friend", role: "king" } }, { body: { to: "nobody at all", role: "viewer" } }] })).id;
await check("GET /v1/folders/{id}/sharing", `/v1/folders/${folder}/sharing`);
await check("PATCH /v1/folders/{id}/sharing/{member}", `/v1/folders/${folder}/sharing/${folderMember}`, { body: { role: "editor" }, wrong: [{ body: { role: "king" } }, { path: `/v1/folders/${folder}/sharing/s_none`, body: { role: "editor" } }] });
await check("GET /v1/folders/{id}/activity", `/v1/folders/${folder}/activity`);
await check("PUT /v1/folders/{id}/archive", `/v1/folders/${folder}/archive`, { body: { archived: true }, wrong: [{ body: {} }] });
await call("PUT", `/v1/folders/${folder}/archive`, { token: owner.token, body: { archived: false } });
await check("DELETE /v1/folders/{id}/sharing/{member}", `/v1/folders/${folder}/sharing/${folderMember}`, { ok: [204] });

// --- docs
const text = "# Every call\n\nThe first paragraph to change.\n\nThe second paragraph.\n";
const doc = (await check("POST /v1/docs", "/v1/docs", { ...mine, ok: [201], body: { title: "Every call", markdown: text }, wrong: [{ body: { folder_id: "f_none" } }, notJson] })).id;
const at = `/v1/docs/${doc}`;
await check("GET /v1/docs", "/v1/docs", mine);
await check("GET /v1/library", "/v1/library", { ...mine, wrong: [{ path: "/v1/library?folder=f_none" }] });
await check("GET /v1/docs/{id}", at, { wrong: [{ path: "/v1/docs/d_none" }, { path: "/v1/docs/%00" }] });
await check("PATCH /v1/docs/{id}", at, { body: { title: "Every call 🧪", folder_id: folder }, wrong: [{ body: { folder_id: "f_none" } }, notJson] });
await check("GET /v1/docs/{id}/markdown", `${at}/markdown`, { wrong: [{ path: "/v1/docs/d_none/markdown" }] });
await check("PUT /v1/docs/{id}/markdown", `${at}/markdown`, { body: { markdown: `${text}\nA third.\n` }, wrong: [{ body: {} }, notJson] });
await check("POST /v1/docs/{id}/edits", `${at}/edits`, { body: { edits: [{ old: "to change", new: "that changed" }] }, wrong: [{ body: { edits: [{ old: "not in the doc", new: "x" }] } }, { body: {} }] });
await check("GET /v1/docs/{id}/prosemirror", `${at}/prosemirror`);
await check("GET /v1/docs/{id}/authorship", `${at}/authorship`);
await check("GET /v1/docs/{id}/backlinks", `${at}/backlinks`);
await check("GET /v1/docs/{id}/context", `${at}/context`);
await check("GET /v1/docs/{id}/activity", `${at}/activity`);
await check("GET /v1/links", "/v1/links?title=Every%20call", mine);
await check("GET /v1/search", "/v1/search?q=second", mine);
await check("GET /v1/docs/{id}/export", `${at}/export?format=docx`, { wrong: [{ path: `${at}/export?format=exe` }] });
const styled = await check("GET /v1/docs/{id}/beautiful-pdf", `${at}/beautiful-pdf`, { ok: [307] });
// It sends people to the website with a ticket, and with that the website reads the doc back.
const ticket = new URL(styled.location ?? "http://x/").searchParams.get("ticket") ?? "none";
await check("GET /v1/docs/{id}/beautiful-pdf/source", `${at}/beautiful-pdf/source?ticket=${encodeURIComponent(ticket)}`, { ...free, wrong: [{ path: `${at}/beautiful-pdf/source?ticket=none` }] });

// --- files
const picture = { bytes: fixture("dot.png"), name: "dot.png" };
const asset = (await check("POST /v1/docs/{id}/assets", `${at}/assets`, { ok: [201], file: picture, wrong: [{ file: { bytes: "text", name: "dot.png" } }, { file: undefined, raw: "" }] })).id;
await check("GET /v1/assets/{id}", `/v1/assets/${asset}`, { wrong: [{ path: "/v1/assets/a_none" }] });
await check("POST /v1/docs/import", "/v1/docs/import", { ...mine, ok: [201], file: { bytes: fixture("rich.docx"), name: "rich.docx" }, wrong: [{ file: { bytes: "MZ", name: "program.exe" } }, { file: { bytes: "nothing", name: "broken.docx" } }] });
await check("POST /v1/docs/{id}/import", `${at}/import`, { file: { bytes: "# On top\n\nNew text to change.\n", name: "top.md" }, wrong: [{ file: { bytes: fixture("rich.pdf"), name: "rich.pdf" } }] });
await check("POST /v1/uploads", "/v1/uploads", { ...mine, body: { path: `${at}/assets` }, wrong: [{ body: { path: "/v1/me" } }, notJson] });
const pdf = (await call("POST", "/v1/docs/import", { token: owner.token, file: { bytes: fixture("rich.pdf"), name: "rich.pdf" } })).body.id;
await check("GET /v1/docs/{id}/original", `/v1/docs/${pdf}/original`, { wrong: [{ path: `${at}/original` }] });
await check("POST /v1/docs/{id}/convert", `/v1/docs/${pdf}/convert`, { wrong: [{ path: `${at}/convert` }] });

// --- sharing
const member = (await check("POST /v1/docs/{id}/sharing", `${at}/sharing`, { ok: [201], body: { to: "c:every_friend", role: "viewer" }, wrong: [{ body: { to: "c:every_friend", role: "king" } }, { body: { to: "c:not_there" } }, notJson] })).id;
await check("GET /v1/docs/{id}/sharing", `${at}/sharing`);
await check("PATCH /v1/docs/{id}/sharing/{member}", `${at}/sharing/${member}`, { body: { role: "editor" }, wrong: [{ body: { role: "king" } }, { path: `${at}/sharing/s_none`, body: { role: "editor" } }] });
await check("GET /v1/docs/{id}/viewers", `${at}/viewers`);
await check("PUT /v1/docs/{id}/public", `${at}/public`, { body: { access: "view", require_email: true }, wrong: [{ body: { access: "all" } }, notJson] });
await check("POST /v1/docs/{id}/visits", `${at}/visits`, { ...free, body: { email: "reader@example.test" }, wrong: [{ body: { email: "nobody" } }, notJson] });
await call("PUT", `${at}/public`, { token: owner.token, body: { access: "none", require_email: false } });

// --- comments
const thread = await check("POST /v1/docs/{id}/threads", `${at}/threads`, { ok: [201], body: { anchor: { kind: "text", quote: "New text" }, body: "Why?" }, wrong: [{ body: { anchor: { kind: "smell" }, body: "x" } }, { body: { anchor: { kind: "text", quote: "not in the doc" }, body: "x" } }] });
await check("GET /v1/docs/{id}/threads", `${at}/threads`);
const threadId = thread?.id ?? thread?.thread?.id;
const comment = await check("POST /v1/threads/{id}/comments", `/v1/threads/${threadId}/comments`, { ok: [201], body: { body: "Because." }, wrong: [{ body: { body: "" } }, { path: "/v1/threads/t_none/comments", body: { body: "x" } }] });
const commentId = comment?.id ?? comment?.comment?.id;
await check("PATCH /v1/comments/{id}", `/v1/comments/${commentId}`, { body: { body: "Because, really." }, wrong: [{ body: { body: "" } }, { path: "/v1/comments/m_none", body: { body: "x" } }] });
await check("POST /v1/comments/{id}/reactions", `/v1/comments/${commentId}/reactions`, { body: { emoji: "👍" }, wrong: [{ body: { emoji: "" } }, notJson] });
await check("POST /v1/threads/{id}/read", `/v1/threads/${threadId}/read`, { body: { activity_version: 1 }, wrong: [{ body: { activity_version: "x" } }] });
await check("POST /v1/threads/{id}/resolve", `/v1/threads/${threadId}/resolve`, { wrong: [{ path: "/v1/threads/t_none/resolve" }] });
await check("POST /v1/threads/{id}/reopen", `/v1/threads/${threadId}/reopen`);
await check("DELETE /v1/comments/{id}", `/v1/comments/${commentId}`, { ok: [204] });

// --- voice comments: half a second of a tone, as a WAV file
const wav = Buffer.alloc(44 + 16_000);
wav.write("RIFF", 0); wav.writeUInt32LE(36 + 16_000, 4); wav.write("WAVEfmt ", 8); wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22);
wav.writeUInt32LE(16_000, 24); wav.writeUInt32LE(32_000, 28); wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write("data", 36); wav.writeUInt32LE(16_000, 40);
for (let n = 0; n < 8000; n++) wav.writeInt16LE(Math.round(9000 * Math.sin(n / 6)), 44 + 2 * n);
const sound = { bytes: wav, name: "voice.wav", field: "audio" };
const recording = (await check("POST /v1/docs/{id}/recordings", `${at}/recordings`, { ok: [201], file: sound, wrong: [{ file: { ...sound, bytes: "no sound" } }] })).id;
await check("GET /v1/recordings/{id}", `/v1/recordings/${recording}`, { wrong: [{ path: "/v1/recordings/r_none" }] });
await check("POST /v1/recordings/{id}/transcribe", `/v1/recordings/${recording}/transcribe`);
const upload = (await check("POST /v1/docs/{id}/recording-uploads", `${at}/recording-uploads`)).id;
await check("PUT /v1/recording-uploads/{id}", `/v1/recording-uploads/${upload}?offset=0`, { raw: wav, wrong: [{ path: `/v1/recording-uploads/${upload}?offset=99`, raw: wav }, { path: `/v1/recording-uploads/${upload}?offset=0`, raw: "" }] });
await check("POST /v1/recording-uploads/{id}/finish", `/v1/recording-uploads/${upload}/finish`, { ok: [201], wrong: [{ path: "/v1/recording-uploads/u_none/finish" }] });
const cancelled = (await call("POST", `${at}/recording-uploads`, { token: owner.token })).body?.id;
await check("DELETE /v1/recording-uploads/{id}", `/v1/recording-uploads/${cancelled}`, { ok: [204], other: false });

// --- suggestions and versions
const suggest = () => call("POST", `${at}/edits`, { token: owner.token, body: { suggest: true, edits: [{ old: "New text", new: "Suggested text" }] } });
await suggest();
const suggestions = await check("GET /v1/docs/{id}/suggestions", `${at}/suggestions`);
const suggestion = (suggestions?.suggestions ?? suggestions?.items ?? suggestions)?.[0]?.id;
await check("POST /v1/docs/{id}/suggestions/{sid}/{action}", `${at}/suggestions/${suggestion}/reject`, { wrong: [{ path: `${at}/suggestions/${suggestion}/eat` }, { path: `${at}/suggestions/none/accept` }] });
await suggest();
await check("POST /v1/docs/{id}/suggestions/{action}", `${at}/suggestions/accept-all`, { wrong: [{ path: `${at}/suggestions/eat` }] });
const seq = (await call("GET", at, { token: owner.token })).body.seq;
await check("GET /v1/docs/{id}/versions", `${at}/versions`);
await check("GET /v1/docs/{id}/versions/{seq}/markdown", `${at}/versions/${seq}/markdown`, { wrong: [{ path: `${at}/versions/99999/markdown` }, { path: `${at}/versions/x/markdown` }] });
await check("PUT /v1/docs/{id}/versions/{seq}/name", `${at}/versions/${seq}/name`, { body: { name: "Good one" }, wrong: [{ body: { name: "" } }, notJson] });
await check("DELETE /v1/docs/{id}/versions/{seq}/name", `${at}/versions/${seq}/name`, { ok: [204] });
await check("GET /v1/docs/{id}/compare", `${at}/compare?from=1&to=${seq}`, { wrong: [{ path: `${at}/compare?from=1&to=99999` }, { path: `${at}/compare` }] });
await check("POST /v1/docs/{id}/restore-version", `${at}/restore-version`, { body: { seq: 1 }, wrong: [{ body: { seq: 99999 } }, { body: {} }] });
await check("POST /v1/docs/{id}/undo", `${at}/undo`, { body: { account: "c:every_owner", since: seq }, wrong: [{ body: { account: "nobody", since: seq } }, { body: { account: "c:every_owner", since: 99999 } }] });
await check("POST /v1/docs/{id}/copy", `${at}/copy`, { ok: [201], body: {}, wrong: [{ body: { seq: 99999 } }] });

// --- live: the calls around it
await check("POST /v1/docs/{id}/live", `${at}/live`);
await check("GET /v1/docs/{id}/events", `${at}/events`, { wrong: [{ path: "/v1/docs/d_none/events" }] });
await check("GET /v1/docs/{id}/join", `${at}/join`);
await check("GET /v1/live/{id}", `/v1/live/${doc}?ticket=none`, { ...free, ok: [400, 401, 403, 426] });
await check("GET /v1/ting", "/v1/ting", free);
await check("GET /v1/ting/live", "/v1/ting/live", { ...free, ok: [400, 426] });
await check("POST /v1/docs/{id}/notifications", `${at}/notifications`, { ok: [200, 409], body: { session_id: "receiver_none", binding: "b", revision: 1 }, wrong: [{ body: { session_id: "x", binding: "b", revision: 0 } }, notJson] });

// --- handing over, trash, activity
const events = (await call("GET", `${at}/activity`, { token: owner.token })).body;
const renamed = (events?.activity ?? events?.events ?? events?.items ?? []).find(e => e.kind === "doc.renamed");
await check("POST /v1/activity/{id}/undo", `/v1/activity/${renamed?.id}/undo`, { wrong: [{ path: "/v1/activity/0/undo" }, { path: "/v1/activity/x/undo" }] });
await check("DELETE /v1/docs/{id}/sharing/{member}", `${at}/sharing/${member}`, { ok: [204] });
const offer = await check("POST /v1/docs/{id}/transfer", `${at}/transfer`, { body: { to: "c:every_friend" }, wrong: [{ body: { to: "nobody" } }, notJson] });
const transfers = await check("GET /v1/transfers", "/v1/transfers", { as: friend, other: false });
const transfer = offer?.transfer?.id ?? offer?.id ?? (transfers?.incoming ?? transfers?.transfers ?? transfers?.items ?? [])[0]?.id;
await check("POST /v1/transfers/{id}/{action}", `/v1/transfers/${transfer}/decline`, { as: friend, wrong: [{ path: `/v1/transfers/${transfer}/eat` }] });
await check("POST /v1/folders/{id}/transfer", `/v1/folders/${folder}/transfer`, { body: { to: "c:every_friend" }, wrong: [{ body: { to: "nobody" } }] });
await check("PUT /v1/docs/{id}/archive", `${at}/archive`, { body: { archived: true }, wrong: [{ body: {} }] });
await call("PUT", `${at}/archive`, { token: owner.token, body: { archived: false } });
await check("DELETE /v1/docs/{id}", at, { ok: [204], wrong: [{ path: "/v1/docs/d_none" }] });
await check("POST /v1/docs/{id}/restore", `${at}/restore`);
await call("DELETE", at, { token: owner.token });
await check("DELETE /v1/docs/{id}/permanently", `${at}/permanently?confirm=${doc}`, { ok: [204], wrong: [{ path: `${at}/permanently` }] });
await check("DELETE /v1/folders/{id}", `/v1/folders/${folder}`, { ok: [204] });
await check("POST /v1/folders/{id}/restore", `/v1/folders/${folder}/restore`);
await call("DELETE", `/v1/folders/${folder}`, { token: owner.token });
await check("DELETE /v1/folders/{id}/permanently", `/v1/folders/${folder}/permanently?confirm=${folder}`, { ok: [204], wrong: [{ path: `/v1/folders/${folder}/permanently` }] });

// --- messages from Accounts, which are not in the list: signed by it, or refused
const event = JSON.stringify({ event_id: "evt_1", type: "account.updated", created_at: new Date().toISOString(), data: { uuid: friend.uuid } });
const time = String(Math.floor(Date.now() / 1000));
const signature = `v1=${createHmac("sha256", "made-up-for-the-test").update(`${time}.${event}`).digest("hex")}`;
const webhook = (sent, body = event) => call("POST", "/v1/webhooks/accounts", { raw: body, headers: { "content-type": "application/json", ...sent } });
const names = { "x-accounts-timestamp": time, "x-accounts-signature": signature };
for (const [what, answer, status] of [
  ["signed", await webhook(names), 204],
  ["changed after signing", await webhook(names, event.replace("evt_1", "evt_2")), 401],
  ["not signed", await webhook({}), 401],
]) {
  if (answer.status !== status) problems.push(`POST /v1/webhooks/accounts ${what}: ${answer.status} ${answer.text.slice(0, 200)}`);
}

const missing = Object.entries(list?.paths ?? {}).flatMap(([path, methods]) =>
  Object.keys(methods).filter(m => ["get", "post", "put", "patch", "delete"].includes(m)).map(m => `${m.toUpperCase()} ${path}`)).filter(route => !made.has(route));
for (const route of missing) problems.push(`${route} is in the list and was not called`);
for (const problem of problems) console.error(`   NO  ${problem}`);
if (problems.length) process.exit(1);
console.log(`   ok  ${made.size} routes, ${calls} calls`);
