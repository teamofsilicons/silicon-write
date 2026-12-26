// An edit through the API ends in the middle of being saved, because its caller is gone. Whether it was saved or not:
// everybody goes on with what is stored, and what others save next is there when the doc is loaded again.
// And the connection to Postgres breaks while a change is committed: the change is there once, not twice and not never.
// And a copy freezes while it holds a doc: Postgres gives the doc back to the others.
// And someone loses their right while their edit waits: it isn't stored.
//
//   node deploy/pods/unfinished-edits.mjs IMAGE
//   WRITE_API_BINARY=target/debug/write-api node deploy/pods/unfinished-edits.mjs
import { spawn } from "node:child_process";
import http from "node:http";
import { resolve } from "node:path";
import { open, prepare } from "./live-browser.mjs";
import { Stack, request, sleep, until } from "./live-stack.mjs";

const image = process.argv[2];
const binary = process.env.WRITE_API_BINARY && resolve(process.env.WRITE_API_BINARY);
if (!image && !binary) {
  console.error("Say which image to test: node deploy/pods/unfinished-edits.mjs IMAGE");
  process.exit(2);
}
/** All checks of a complete run. */
const CHECKS = 24;
let [good, bad] = [0, 0];
const check = (what, ok, found = "") => {
  if (ok) good++;
  else bad++;
  console.log(`${ok ? "   ok  " : "   NO  "}${what}${found === "" ? "" : `: ${JSON.stringify(found)}`}`);
};

const stack = new Stack({ image, binary });

/** What stands between Write and Postgres (between.mjs). */
const between = {
  ask: (method, path, timeout) => request(stack.between, method, path, { timeout }),
  /** Waits at the next message with this text. `there` ends when it has come. */
  async waitAt(text) {
    await this.ask("POST", `/at/${text}`);
    return { there: this.ask("GET", "/there", 15_000) };
  },
};

/** Holds a doc's row in another transaction, as another copy does while it stores a change, and returns what lets it go. */
async function hold(doc) {
  const child = spawn("docker", ["exec", "-i", stack.container, "psql", "-U", "postgres", "-d", "write", "-qAt"], { stdio: ["pipe", "pipe", "inherit"] });
  child.stdin.write(`begin;\nselect 'held' from docs where id = '${doc}' for no key update;\n`);
  await new Promise(done => child.stdout.on("data", part => String(part).includes("held") && done()));
  return () => new Promise(done => { child.on("exit", done); child.stdin.end("rollback;\n"); });
}
const waits = text => until(`"${text}" to wait`, async () =>
  (await stack.sql(`select count(*) from pg_stat_activity where usename = 'write' and wait_event_type = 'Lock' and query like '%${text}%'`)) !== "0", 10_000, 50);

/** Sends an edit, and returns what ends its connection. */
function edit(person, doc, old, next) {
  const sent = http.request(`${stack.address.url}/v1/docs/${doc}/edits`, { method: "POST", agent: false, headers: { authorization: `Bearer ${person.token}`, "content-type": "application/json" } });
  sent.on("error", () => {});
  sent.end(JSON.stringify({ edits: [{ old, new: next }] }));
  return () => sent.destroy();
}

/** The moments at which the caller leaves. Each returns what makes it leave, once the edit is there. */
const moments = {
  "before its transaction begins": async (person, doc) => {
    const { there } = await between.waitAt("BEGIN");
    const leave = edit(person, doc, "one", "one first");
    await there;
    return leave;
  },
  "while another copy changes the doc": async (person, doc) => {
    const letGo = await hold(doc);
    const leave = edit(person, doc, "one", "one first");
    await waits("select seq, event_seq%for no key update");
    return Object.assign(leave, { letGo });
  },
  "after it is stored, before the answer": async (person, doc) => {
    const { there } = await between.waitAt("COMMIT");
    const leave = edit(person, doc, "one", "one first");
    await there;
    return leave;
  },
};

try {
  const Y = await prepare(stack.folder);
  await stack.start();
  await stack.standBetween();
  let copy = await stack.copy();
  const [owner, other] = [await stack.person(), await stack.person()];
  const call = async (person, method, path, body, wanted) => {
    const answer = await request(stack.address.url, method, path, { token: person.token, body });
    if (answer.status !== wanted) throw new Error(`${method} ${path}: ${answer.status} ${JSON.stringify(answer.body)}`);
    return answer.body;
  };
  const text = ydoc => ydoc.getXmlFragment("default").toString().replace(/<[^>]*>/g, " ").trim();
  const read = async doc => (await call(owner, "GET", `/v1/docs/${doc}/markdown`, undefined, 200)).markdown.trim();
  const stored = async doc => {
    const ydoc = new Y.Doc({ gc: false });
    const rows = (await stack.sql(`select seq, encode(update, 'hex') from doc_updates where doc_id = '${doc}' order by seq`)).split("\n").map(row => row.split("|"));
    for (const [, hex] of rows) Y.applyUpdate(ydoc, Buffer.from(hex, "hex"));
    const last = Number(await stack.sql(`select seq from docs where id = '${doc}'`));
    return { text: text(ydoc), whole: ydoc.store.pendingStructs === null && rows.length === last && Number(rows.at(-1)[0]) === last };
  };

  const docs = [];
  for (const [moment, begin] of Object.entries(moments)) {
    const { id: doc } = await call(owner, "POST", "/v1/docs", { title: moment, markdown: "start one" }, 201);
    await call(owner, "POST", `/v1/docs/${doc}/sharing`, { to: other.id, role: "editor" }, 201);
    // Everybody is known by now, so that the next edit does nothing but save.
    for (const [person, word] of [[owner, "start a"], [other, "start b"]]) await call(person, "POST", `/v1/docs/${doc}/edits`, { edits: [{ old: "start", new: word }] }, 200);
    const page = await open(stack.address.url, other, doc);
    await until("the page", () => page.hasLoaded);
    const leave = await begin(owner, doc);
    leave();
    await sleep(700);
    await (leave.letGo?.() ?? between.ask("POST", "/on"));
    // Or the next one to get that connection would save into a transaction that nobody ends.
    await sleep(500);
    const unended = () => stack.sql("select count(*) from pg_stat_activity where usename = 'write' and state like 'idle in transaction%'");
    const none = await until("no open transaction", async () => (await unended()) === "0", 5_000, 100).then(() => true, () => false);
    check(`${moment}: no connection keeps an open transaction`, none);
    // Somebody else goes on, right beside it.
    await until("the next edit", async () =>
      (await request(stack.address.url, "POST", `/v1/docs/${doc}/edits`, { token: other.token, body: { edits: [{ old: "one", new: "one second" }] } })).status === 200, 15_000, 200);
    const now = await stored(doc);
    check(`${moment}: the stored changes fit together`, now.whole);
    const same = await until("the page to be the same", async () => text(page.ydoc) === (await stored(doc)).text && page.provider.synced, 15_000, 200).then(() => true, () => false);
    check(`${moment}: an open page shows what is stored`, same, same ? now.text : { page: text(page.ydoc), stored: now.text });
    page.destroy();
    docs.push({ moment, doc });
  }

  for (const [what, lost] of [["Postgres never got the COMMIT", "commit"], ["Postgres did the COMMIT, and its answer was lost", "answer"]]) {
    const { id: doc } = await call(owner, "POST", "/v1/docs", { title: what, markdown: "start one" }, 201);
    const page = await open(stack.address.url, owner, doc);
    await until("the page", () => page.hasLoaded);
    const times = async word => (await stored(doc)).text.split(word).length - 1;
    await between.ask("POST", `/lose/${lost}`);
    const answer = await request(stack.address.url, "POST", `/v1/docs/${doc}/edits`, { token: owner.token, body: { edits: [{ old: "one", new: "one edited" }] } });
    check(`${what}: an edit is there once, and its caller hears so`, answer.status === 200 && (await times("edited")) === 1, { status: answer.status, times: await times("edited") });
    await between.ask("POST", `/lose/${lost}`);
    page.ydoc.getXmlFragment("default").get(0).get(0).insert(0, "typed ");
    const saved = await until("the word to be saved", () => !page.hasPendingChanges(), 15_000).then(() => true, () => false);
    check(`${what}: a typed word is there once`, saved && (await times("typed")) === 1, { saved, times: await times("typed") });
    const now = await stored(doc);
    check(`${what}: the page shows what is stored`, now.whole && text(page.ydoc) === now.text, now.text);
    page.destroy();
  }

  {
    const { id: doc } = await call(owner, "POST", "/v1/docs", { title: "Removed", markdown: "start one" }, 201);
    const { id: member } = await call(owner, "POST", `/v1/docs/${doc}/sharing`, { to: other.id, role: "editor" }, 201);
    const send = (person, word) => request(stack.address.url, "POST", `/v1/docs/${doc}/edits`, { token: person.token, body: { edits: [{ old: "one", new: `one ${word}` }] } });
    const letGo = await hold(doc);
    const first = send(owner, "first");
    await waits("select seq, event_seq%for no key update");
    // Allowed now, but in line behind the first one.
    const late = send(other, "late");
    await sleep(500);
    const removal = request(stack.address.url, "DELETE", `/v1/docs/${doc}/sharing/${member}`, { token: owner.token });
    await waits("update docs set access_version");
    await letGo();
    const answers = (await Promise.all([first, removal, late])).map(answer => answer.status);
    const now = (await stored(doc)).text;
    check("someone is removed while their edit waits: it isn't stored", now === "start one first" && answers[0] === 200 && answers[1] === 204 && answers[2] === 503, { answers, now });
  }

  {
    const { id: doc } = await call(owner, "POST", "/v1/docs", { title: "Frozen", markdown: "start one" }, 201);
    const page = await open(stack.address.url, owner, doc);
    await until("the page", () => page.hasLoaded);
    await between.ask("POST", "/lose/both");
    page.ydoc.getXmlFragment("default").get(0).get(0).insert(0, "typed ");
    await until("the change to hold the doc", async () => (await stack.sql("select count(*) from pg_stat_activity where usename = 'write' and state = 'idle in transaction'")) === "1", 10_000, 50);
    const since = Date.now();
    // Without the limit in database.rs this would wait as long as the copy is frozen.
    const free = await stack.sql(`set lock_timeout = '30s'; update docs set title = title where id = '${doc}'`).then(() => true, () => false);
    check("a copy that freezes in the middle of a change: another one can write in the doc again", free, `after ${(Date.now() - since) / 1000} s`);
    const saved = await until("the word to be saved", () => !page.hasPendingChanges(), 30_000).then(() => true, () => false);
    const times = (await stored(doc)).text.split("typed").length - 1;
    check("a copy that freezes in the middle of a change: the word is there once, and its page says so", saved && times === 1, { saved, times });
    page.destroy();
  }

  await stack.end(copy, "SIGKILL");
  copy = await stack.copy();
  for (const { moment, doc } of docs) {
    const now = await read(doc);
    check(`${moment}: the next edit is there when the doc is loaded again`, /\bsecond\b/.test(now), now);
    const page = await open(stack.address.url, other, doc);
    let refused = "";
    page.on(event => { if (event.type === "rejected") refused = event.reason; });
    await until("the page", () => page.hasLoaded);
    page.ydoc.getXmlFragment("default").get(0).get(0).insert(0, "typed ");
    const saved = await until("the word to be saved", () => !page.hasPendingChanges(), 12_000).then(() => true, () => false);
    check(`${moment}: people go on writing`, saved && (await stored(doc)).text.startsWith("typed "), refused);
    page.destroy();
  }
} catch (error) {
  bad++;
  console.error(`   NO  it broke off: ${error.stack}`);
  for (const copy of stack.copies.slice(-1)) console.error((await copy.log().catch(() => "")).slice(-3000));
}
await stack.stop();
console.log(`${good} of ${CHECKS} checks passed`);
process.exit(bad || good !== CHECKS ? 1 : 0);
