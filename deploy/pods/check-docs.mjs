// `write-api check-docs`: finds docs that don't load completely from their stored changes, says so in numbers only, and
// changes nothing. It runs on a database from before the newest migrations too.
//
//   node deploy/pods/check-docs.mjs IMAGE
//   WRITE_API_BINARY=target/debug/write-api node deploy/pods/check-docs.mjs
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { prepare } from "./live-browser.mjs";
import { Stack, request, until } from "./live-stack.mjs";

const image = process.argv[2];
const binary = process.env.WRITE_API_BINARY && resolve(process.env.WRITE_API_BINARY);
if (!image && !binary) {
  console.error("Say which image to test: node deploy/pods/check-docs.mjs IMAGE");
  process.exit(2);
}
/** All checks of a complete run. */
const CHECKS = 13;
let [good, bad] = [0, 0];
const check = (what, ok, found = "") => {
  if (ok) good++;
  else bad++;
  console.log(`${ok ? "   ok  " : "   NO  "}${what}${found === "" ? "" : `: ${JSON.stringify(found)}`}`);
};
const stack = new Stack({ image, binary });
const numbers = out => out.split("\n").map(line => line.match(/^[a-z', ]+: (\d+)$/)?.[1]).filter(Boolean).map(Number);
/** Everything in the database. (Postgres writes a new random word into each dump.) */
const everything = () => createHash("sha256").update(execFileSync("docker", ["exec", stack.container, "pg_dump", "-U", "postgres", "write"], { maxBuffer: 1 << 28 })
  .toString().replace(/^\\(un)?restrict .*$/gm, "")).digest("hex");

const rowsOf = async id => (await stack.sql(`select encode(update, 'hex') from doc_updates where doc_id = '${id}' order by seq`)).split("\n");
const textOf = id => stack.sql(`select plain_text from docs where id = '${id}'`);

try {
  const Y = await prepare(stack.folder);
  /** Saves the whole doc at its last change, as the backend does every 200 changes: with what is waiting for a missing part, or without. */
  const checkpoint = async ({ id, last }, waiting = true) => {
    const ydoc = new Y.Doc({ gc: false });
    for (const row of await rowsOf(id)) Y.applyUpdate(ydoc, Buffer.from(row, "hex"));
    if (!waiting) ydoc.store.pendingStructs = ydoc.store.pendingDs = null;
    await stack.sql(`insert into doc_checkpoints (doc_id, seq, state) values ('${id}', ${last}, '\\x${Buffer.from(Y.encodeStateAsUpdate(ydoc)).toString("hex")}')`);
  };
  await stack.start();
  let copy = await stack.copy();
  const owner = await stack.person();
  const call = async (path, body, wanted) => {
    const answer = await request(stack.address.url, "POST", path, { token: owner.token, body });
    if (answer.status !== wanted) throw new Error(`${path}: ${answer.status} ${JSON.stringify(answer.body)}`);
    return answer.body;
  };
  const docs = {};
  for (const name of ["whole", "part", "words", "both", "behind", "unreadable", "replaced", "covered", "healed"]) {
    const { id } = await call("/v1/docs", { title: `Title ${name}`, markdown: "start one" }, 201);
    docs[name] = { id, before: await stack.sql(`select plain_text from docs where id = '${id}'`) };
    await call(`/v1/docs/${id}/edits`, { edits: [{ old: "one", new: "one middle" }] }, 200);
    await call(`/v1/docs/${id}/edits`, { edits: [{ old: "middle", new: "middle later" }] }, 200);
    if (name === "behind") {
      docs[name].earlier = await stack.sql(`select plain_text from docs where id = '${id}'`);
      await call(`/v1/docs/${id}/edits`, { edits: [{ old: " later", new: "" }] }, 200);
    }
    docs[name].last = Number(await stack.sql(`select seq from docs where id = '${id}'`));
  }
  await stack.end(copy, "SIGTERM");

  const healthy = await stack.program("check-docs");
  check("healthy docs: it finds nothing and ends with 0", healthy.code === 0 && String(numbers(healthy.out)) === "9,0,0,0,0,0,0,0,0,0,0,0", { code: healthy.code, numbers: numbers(healthy.out) });

  // The change in the middle is gone, and the last one builds on it.
  await checkpoint(docs.healed);
  for (const { id, last } of [docs.part, docs.both, docs.replaced, docs.covered, docs.healed]) await stack.sql(`delete from doc_updates where doc_id = '${id}' and seq = ${last - 1}`);
  await stack.sql(`update docs set plain_text = '${docs.part.before}' where id = '${docs.part.id}'`);
  await stack.sql(`update docs set plain_text = plain_text || ' more' where id = '${docs.words.id}'`);
  // Search knows the text from before the last change, which took a word away.
  await stack.sql(`update docs set plain_text = '${docs.behind.earlier}' where id = '${docs.behind.id}'`);
  await stack.sql(`update doc_updates set update = '\\xffffff' where doc_id = '${docs.unreadable.id}' and seq = ${docs.unreadable.last}`);
  // A whole copy made after the doc was loaded without the hidden change hides that something is missing.
  await checkpoint(docs.covered, false);
  // The next change replaces what search knew. The doc `replaced` had days between the two, `covered` only a minute.
  copy = await stack.copy();
  for (const { id } of [docs.replaced, docs.covered]) {
    await call(`/v1/docs/${id}/edits`, { edits: [{ old: "start", new: "begin" }] }, 200);
    await until("search to know it", async () => (await textOf(id)).includes("begin"));
  }
  await stack.end(copy, "SIGTERM");
  const stored = ({ id }, seq, at) => stack.sql(`update doc_updates set created_at = '${at}Z' where doc_id = '${id}' and seq ${seq}`);
  for (const doc of Object.values(docs)) await stored(doc, `<= ${doc.last}`, "2026-03-01 10:00");
  await stored(docs.replaced, `> ${docs.replaced.last}`, "2026-03-05 10:00");
  await stored(docs.covered, `= ${docs.covered.last}`, "2026-04-01 10:00");
  await stored(docs.covered, `> ${docs.covered.last}`, "2026-04-01 10:01");
  const before = everything();
  const found = await stack.program("check-docs");
  check("it finds each kind once and ends with 1", found.code === 1 && String(numbers(found.out)) === "9,3,1,1,1,1,4,1,0,0,2,1", { code: found.code, numbers: numbers(found.out) });
  check("it says that words only search has are no proof", found.out.includes("a hint and no proof"));
  check("it says since when", found.out.includes("a part is missing since: 2026-03-01 in the first doc, 2026-04-01 in the last\n"));
  const secret = /start|begin|middle|later|\bmore\b|Title/;
  const expected = /^([a-z', ]+: \d+|a part is missing since: [\d-]+ in the first doc, [\d-]+ in the last|Words that only search has are a hint .*|Where search is behind, everything is stored\. .*)$/;
  const others = found.said.trim().split("\n").filter(line => !expected.test(line));
  check("it shows only this, no text, no title and no id", others.length === 0 && !secret.test(found.said) && !Object.values(docs).some(({ id }) => found.said.includes(id)), others);
  const listed = await stack.program("check-docs", "--list");
  const kinds = { part: "a part is missing", words: "search has words the doc doesn't have", both: "both", behind: "search is behind", unreadable: "can't be loaded", replaced: "a part is missing", covered: "a part is missing" };
  const lines = listed.out.split("\n");
  check("--list names the docs it found, and only them", Object.entries(kinds).every(([name, kind]) => lines.includes(`${docs[name].id} ${kind}`)) && ![docs.whole, docs.healed].some(({ id }) => listed.out.includes(id)) && !secret.test(listed.said));
  const at = (...days) => days.map(day => Date.parse(`${day}Z`) / 1000).join(",");
  const older = await stack.program("check-docs", "--backups", at("2026-02-01T00:00", "2026-03-03T00:00", "2026-04-02T00:00"));
  check("with the times of older backups: it counts the doc whose hidden words must be in one", older.code === 1 && String(numbers(older.out)) === "9,3,1,1,1,1,4,1,3,1,1,1", { code: older.code, numbers: numbers(older.out) });
  const wrong = await stack.program("check-docs", "--backups", "yesterday");
  check("a wrong time ends with 2 and no numbers", wrong.code === 2 && numbers(wrong.out).length === 0, { code: wrong.code });
  check("it changes nothing", everything() === before);

  // As the database is before `migrate` brought it up to this version.
  await stack.sql(`alter table docs drop column indexed_seq, drop column event_seq, drop column access_version;
    alter table email_outbox drop column next_at; drop table files_to_delete, leases, doc_events, doc_index_due, live_copies, live_presence,
    live_tickets, ting_watches, ting_receivers; delete from _sqlx_migrations where version >= 12`);
  const old = await stack.program("check-docs");
  check("it says the same before migrate", old.code === 1 && old.out === found.out, { code: old.code, numbers: numbers(old.out) });
  const migrated = await stack.program("migrate");
  check("migrate works afterwards", migrated.code === 0);
  await stack.sql("drop table doc_checkpoints");
  const stopped = await stack.program("check-docs");
  check("a check that isn't possible ends with 2 and no numbers", stopped.code === 2 && numbers(stopped.out).length === 0, { code: stopped.code });
  await stack.sql("truncate docs cascade");
  const empty = await stack.program("check-docs");
  check("a database without docs isn't a good result: it ends with 2", empty.code === 2 && empty.said.includes("has no docs") && numbers(empty.out).length === 0, { code: empty.code });
} catch (error) {
  bad++;
  console.error(`   NO  it broke off: ${error.stack}`);
  for (const copy of stack.copies.slice(-1)) console.error((await copy.log().catch(() => "")).slice(-3000));
}
await stack.stop();
console.log(`${good} of ${CHECKS} checks passed`);
process.exit(bad || good !== CHECKS ? 1 : 0);
