// The steps of restart.sh and two-copies.sh. It runs inside the test's network and needs only Node.
// The steps ask copy-1 and copy-2 in turn; in restart.sh both names lead to the one copy.
//   node checks.mjs <step> [arguments]
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";

const [step, ...args] = process.argv.slice(2);
const MEMORY = "/tmp/remembered.json";
const remember = value => writeFileSync(MEMORY, JSON.stringify(value));
const remembered = () => JSON.parse(readFileSync(MEMORY, "utf8"));
const pause = ms => new Promise(done => setTimeout(done, ms));
const ok = what => console.log(`   ok  ${what}`);
const fixture = name => readFileSync(`/fixtures/formats/${name}`);

async function call(copy, method, path, { token, body, file, timeout = 90_000 } = {}) {
  const headers = token ? { authorization: `Bearer ${token}` } : {};
  if (file) {
    body = new FormData();
    body.set("file", new Blob([file.bytes]), file.name);
  } else if (body !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(body);
  }
  const answer = await fetch(`http://${copy}:8080${path}`, { method, headers, body, signal: AbortSignal.timeout(timeout) });
  const bytes = Buffer.from(await answer.arrayBuffer());
  const isJson = answer.headers.get("content-type")?.includes("json");
  return { status: answer.status, bytes, body: isJson ? JSON.parse(bytes.toString() || "null") : null };
}
async function must(status, copy, method, path, options) {
  const answer = await call(copy, method, path, options);
  assert.equal(answer.status, status, `${method} ${path} at ${copy}: ${answer.status} ${answer.bytes.toString().slice(0, 400)}`);
  return answer;
}
/** About a hundred pages with headings, paragraphs and tables, much longer than the files in `fixtures`. */
function longReport() {
  const sections = 150;
  const paragraph = `${"Some words that fill a line of this report, over and over again. ".repeat(8)}\\par `;
  const table = [1, 2, 3, 4, 5].map(row => `\\trowd\\cellx3000\\cellx6000\\intbl Row ${row}\\cell\\intbl Value\\cell\\row `).join("");
  const text = Array.from({ length: sections }, (_, n) => `{\\b\\fs32 Section ${n + 1}}\\par ${paragraph.repeat(4)}${table}\\pard `).join("");
  return { sections, bytes: Buffer.from(`{\\rtf1\\ansi{\\fonttbl{\\f0 DejaVu Sans;}}\\f0\\fs22 ${text}}`) };
}

const standIn = (method, path, body) => call("stand-ins", method, path, { body }).then(answer => answer.body);

async function until(what, check, seconds = 60) {
  const end = Date.now() + seconds * 1000;
  for (;;) {
    let last;
    try {
      last = await check();
      if (last === true) return;
    } catch (error) {
      last = error.message;
    }
    if (Date.now() > end) assert.fail(`${what} did not happen in ${seconds} s: ${JSON.stringify(last)}`);
    await pause(300);
  }
}

const steps = {
  async "not-ready"(copy) {
    await until("the start", async () => (await call(copy, "GET", "/healthz")).status === 200);
    await must(503, copy, "GET", "/readyz");
    ok("without its tables a copy is healthy and not ready");
  },

  async ready(...copies) {
    for (const copy of copies) await until(`${copy} getting ready`, async () => (await call(copy, "GET", "/readyz")).status === 200);
    ok(`${copies.join(" and ")} ready`);
  },

  async share() {
    const owner = await standIn("POST", "/_account", { id: "c:owner" });
    const friend = await standIn("POST", "/_account", { id: "c:friend" });
    await must(401, "copy-1", "GET", "/v1/me");
    // A new sign-in sends many requests at once, to any copy. Both do its first-time work only once.
    const first = await Promise.all(Array.from({ length: 12 }, (_, n) => call(`copy-${1 + (n % 2)}`, "GET", "/v1/me", { token: owner.token })));
    assert.deepEqual(first.map(a => a.status), first.map(() => 200));
    await must(200, "copy-1", "GET", "/v1/me", { token: friend.token });
    await until("registering with Ting", async () => {
      const { subscriptions } = await standIn("GET", "/_seen");
      return (subscriptions[owner.uuid] === 1 && subscriptions[friend.uuid] === 1) || subscriptions;
    });
    ok("a new sign-in's first requests register with Ting once");

    const doc = (await must(201, "copy-1", "POST", "/v1/docs", { token: owner.token, body: { title: "Kept 📝", markdown: "# Hello\n\nWritten on copy 1. ünïcödé" } })).body;
    const read = await must(200, "copy-2", "GET", `/v1/docs/${doc.id}/markdown`, { token: owner.token });
    assert.match(read.body.markdown, /Written on copy 1. ünïcödé/);
    ok("a doc that was made is read");
    await must(404, "copy-2", "GET", `/v1/docs/${doc.id}`, { token: friend.token });
    await must(201, "copy-1", "POST", `/v1/docs/${doc.id}/sharing`, { token: owner.token, body: { to: "c:friend", role: "editor" } });
    assert.equal((await must(200, "copy-2", "GET", `/v1/docs/${doc.id}`, { token: friend.token })).body.role, "editor");
    ok("a doc that was shared opens");

    const picture = fixture("dot.png");
    const asset = (await must(201, "copy-1", "POST", `/v1/docs/${doc.id}/assets`, { token: owner.token, file: { bytes: picture, name: "dot.png" } })).body;
    assert.deepEqual((await must(200, "copy-2", "GET", `/v1/assets/${asset.id}`, { token: friend.token })).bytes, picture);
    ok("a picture that was uploaded comes back");

    // An invitation by email is taken once, even when both copies see the new account at the same moment.
    await must(201, "copy-1", "POST", `/v1/docs/${doc.id}/sharing`, { token: owner.token, body: { to: "new@example.test", role: "viewer" } });
    const invited = await standIn("POST", "/_account", { id: "c:invited", email: "new@example.test" });
    const opened = await Promise.all(Array.from({ length: 10 }, (_, n) => call(`copy-${1 + (n % 2)}`, "GET", `/v1/docs/${doc.id}`, { token: invited.token })));
    assert.deepEqual(opened.map(a => a.status), opened.map(() => 200));
    const members = (await must(200, "copy-2", "GET", `/v1/docs/${doc.id}/sharing`, { token: owner.token })).body.members;
    assert.equal(members.filter(m => m.account?.uuid === invited.uuid).length, 1);
    ok("an invited person's first requests take the invitation once");

    // A deleted doc's file goes too.
    const gone = (await must(201, "copy-2", "POST", "/v1/docs", { token: owner.token, body: { title: "Gone" } })).body;
    const goneAsset = (await must(201, "copy-2", "POST", `/v1/docs/${gone.id}/assets`, { token: owner.token, file: { bytes: picture, name: "dot.png" } })).body;
    await call("copy-1", "DELETE", `/v1/docs/${gone.id}`, { token: owner.token });
    await must(204, "copy-1", "DELETE", `/v1/docs/${gone.id}/permanently?confirm=${gone.id}`, { token: owner.token });
    await must(404, "copy-2", "GET", `/v1/assets/${goneAsset.id}`, { token: owner.token });
    remember({ owner, friend, doc: doc.id, asset: asset.id });
  },

  /** Who a doc or folder is shared with gets a ting, also somebody who has never used Write: as soon as they do. */
  async tings() {
    const person = id => standIn("POST", "/_account", { id, kind: id.startsWith("si:") ? "silicon" : "carbon" });
    const [owner, friend, newcomer] = [await person("c:sharer"), await person("si:friend"), await person("si:newcomer")];
    const token = owner.token;
    const make = async (kind, body) => (await must(201, "copy-1", "POST", `/v1/${kind}`, { token, body })).body.id;
    const share = async (kind, id, to, role) => (await must(201, "copy-2", "POST", `/v1/${kind}/${id}/sharing`, { token, body: { to, role } })).body.id;
    const unshare = (kind, id, member) => must(204, "copy-1", "DELETE", `/v1/${kind}/${id}/sharing/${member}`, { token });
    const got = async (who, about) => (await standIn("GET", "/_seen")).tings.filter(t => t.for === who.uuid && t.type === "write.docShared" && t.about === about).map(t => t.role);
    const gets = (what, who, about, roles) => until(what, async () => {
      const now = await got(who, about);
      return JSON.stringify(now) === JSON.stringify(roles) || now;
    });
    const waits = (who, count) => until("the tings waiting", async () => {
      const states = (await must(200, "copy-1", "GET", "/v1/dev/outbox")).body.tings.filter(t => t.for === who.uuid).map(t => t.status);
      return (states.length === count && states.every(s => s === "waiting")) || states;
    }, 15);

    await must(200, "copy-1", "GET", "/v1/me", { token: friend.token });
    await until("registering with Ting", async () => (await standIn("GET", "/_seen")).subscriptions[friend.uuid] === 1);
    const doc = await make("docs", { title: "For a friend" });
    const first = await share("docs", doc, "si:friend", "viewer");
    await gets("the ting about a doc", friend, doc, ["viewer"]);
    await must(200, "copy-1", "POST", `/v1/docs/${doc}/sharing`, { token, body: { to: "si:friend", role: "viewer" } });
    const folder = await make("folders", { name: "For a friend" });
    await share("folders", folder, "si:friend", "editor");
    await gets("the ting about a folder", friend, folder, ["editor"]);
    assert.deepEqual(await got(friend, doc), ["viewer"]);
    ok("a doc and a folder that are shared tell their Silicon, once");

    await unshare("docs", doc, first);
    await share("docs", doc, "si:friend", "viewer");
    await gets("the ting about a doc that is shared again", friend, doc, ["viewer", "viewer"]);
    ok("sharing again after taking it back tells them again");

    const [takenBack, kept, keptFolder] = [await make("docs", { title: "Taken back" }), await make("docs", { title: "Kept" }), await make("folders", { name: "Kept" })];
    const member = await share("docs", takenBack, "si:newcomer", "editor");
    await share("docs", kept, "si:newcomer", "commenter");
    await share("folders", keptFolder, "si:newcomer", "viewer");
    await waits(newcomer, 3);
    await unshare("docs", takenBack, member);
    await must(200, "copy-2", "GET", "/v1/me", { token: newcomer.token });
    await gets("the ting that waited for a newcomer", newcomer, kept, ["commenter"]);
    await gets("the ting about a folder that waited", newcomer, keptFolder, ["viewer"]);
    ok("what was shared with somebody new to Write reaches them as soon as they use it");
    await until("the doc that was taken back", async () => {
      const row = (await must(200, "copy-1", "GET", "/v1/dev/outbox")).body.tings.find(t => t.for === newcomer.uuid && t.data.id === takenBack);
      return row.status === "failed" || row.status;
    });
    assert.deepEqual(await got(newcomer, takenBack), []);
    ok("they don't hear about a doc that was taken back in the meantime");

    await standIn("POST", "/_forget", { uuid: friend.uuid });
    const later = await make("docs", { title: "Later" });
    await share("docs", later, "si:friend", "viewer");
    await until("the ting waiting", async () => (await must(200, "copy-1", "GET", "/v1/dev/outbox")).body.tings.find(t => t.data.id === later).status === "waiting", 15);
    await must(200, "copy-1", "GET", "/v1/me", { token: friend.token });
    await gets("the ting after registering again", friend, later, ["viewer"]);
    ok("somebody Ting no longer knows is registered again, and gets what waited");
  },

  async formats() {
    const { owner } = remembered();
    const token = owner.token;
    const files = ["rich.docx", "rich.doc", "rich.odt", "rich.rtf", "rich.html", "rich.md", "rich.pdf"];
    for (const [n, name] of files.entries()) {
      const begun = Date.now();
      const copy = `copy-${1 + (n % 2)}`;
      const doc = (await must(201, copy, "POST", "/v1/docs/import", { token, file: { bytes: fixture(name), name }, timeout: 300_000 })).body;
      if (name.endsWith(".pdf")) {
        assert.equal(doc.kind, "pdf");
        assert.deepEqual((await must(200, "copy-1", "GET", `/v1/docs/${doc.id}/original`, { token })).bytes, fixture(name));
      } else {
        assert.ok((await must(200, "copy-1", "GET", `/v1/docs/${doc.id}/markdown`, { token })).body.markdown.length > 200, name);
      }
      ok(`opened ${name} in ${Date.now() - begun} ms`);
    }
    const doc = (await must(201, "copy-1", "POST", "/v1/docs/import", { token, file: { bytes: fixture("pictures.docx"), name: "pictures.docx" }, timeout: 300_000 })).body;
    const source = (await must(200, "copy-2", "GET", `/v1/docs/${doc.id}/markdown`, { token })).body.markdown;
    assert.match(source, /assets\/a_/, "the pictures in the file became pictures of the doc");
    const starts = { docx: "PK", odt: "PK", doc: "\xD0\xCF\x11\xE0", rtf: "{\\rtf", pdf: "%PDF-", html: "<!DOCTYPE", txt: "", md: "" };
    for (const [format, start] of Object.entries(starts)) {
      const begun = Date.now();
      const made = (await must(200, "copy-2", "GET", `/v1/docs/${doc.id}/export?format=${format}`, { token, timeout: 300_000 })).bytes;
      assert.ok(made.length > 20 && made.toString("latin1").startsWith(start), `${format}: ${made.subarray(0, 40)}`);
      ok(`downloaded as ${format} in ${Date.now() - begun} ms, ${made.length} bytes`);
    }
    // A long report: each format is written once from Write's doc, and read once.
    const { sections, bytes } = longReport();
    const long = (await must(201, "copy-1", "POST", "/v1/docs/import", { token, file: { bytes, name: "long.rtf" }, timeout: 300_000 })).body;
    for (const format of ["odt", "doc", "rtf", "pdf"]) {
      const begun = Date.now();
      const made = (await must(200, "copy-2", "GET", `/v1/docs/${long.id}/export?format=${format}`, { token, timeout: 300_000 })).bytes;
      const downloaded = Date.now() - begun;
      const again = (await must(201, "copy-1", "POST", "/v1/docs/import", { token, file: { bytes: made, name: `long.${format}` }, timeout: 300_000 })).body;
      if (format !== "pdf") {
        const { markdown } = (await must(200, "copy-2", "GET", `/v1/docs/${again.id}/markdown`, { token })).body;
        assert.ok(markdown.includes("Section 1") && markdown.includes(`Section ${sections}`), `${format}: the first or the last section is missing`);
      }
      ok(`a long report as ${format}: downloaded in ${downloaded} ms, ${made.length} bytes, opened again in ${Date.now() - begun - downloaded} ms`);
    }
    const broken = await call("copy-1", "POST", "/v1/docs/import", { token, file: { bytes: Buffer.from("PK\x03\x04 word/ and then nothing"), name: "broken.docx" }, timeout: 300_000 });
    assert.equal(broken.status, 422, broken.bytes.toString());
    ok("a broken file is refused");
  },

  async retry() {
    const { owner } = remembered();
    const answers = await Promise.all([1, 2, 3].map(n => call(`copy-${1 + (n % 2)}`, "POST", "/v1/docs/import", { token: owner.token, file: { bytes: fixture("rich.odt"), name: "rich.odt" }, timeout: 300_000 })));
    assert.deepEqual(answers.map(a => a.status), [201, 201, 201], answers.map(a => a.bytes.toString().slice(0, 200)).join("\n"));
    ok("three files were opened although the converter died in the middle");
  },

  async who() {
    console.log(remembered().friend.uuid);
  },

  async slow(ms) {
    await standIn("POST", "/_slow", { ting: Number(ms), email: Number(ms) });
  },

  /** Each ting and each email of one kind arrived: exactly once, or with at most one of each a second time. */
  async sent(word, count, how) {
    const mine = async () => {
      const { tings, emails } = await standIn("GET", "/_seen");
      return [tings.map(t => t.key), emails.map(e => e.subject)].map(names => names.filter(n => n.startsWith(`${word}-`)));
    };
    await until(`${count} tings and ${count} emails`, async () => {
      const [tings, emails] = await mine();
      return (new Set(tings).size === Number(count) && new Set(emails).size === Number(count)) || [tings.length, emails.length];
    }, 150);
    await pause(how === "exactly" ? 4000 : 1000);
    const [tings, emails] = await mine();
    const most = Number(count) + (how === "exactly" ? 0 : 1);
    assert.ok(tings.length <= most && emails.length <= most, `${tings.length} tings and ${emails.length} emails for ${count} each`);
    ok(`${count} tings arrived as ${tings.length} and ${count} emails as ${emails.length} (${word})`);
  },

  /** Asks both copies like a load balancer: only those that say they are ready. No answer may be missing or wrong. */
  async load() {
    const { owner, doc, asset } = remembered();
    const token = owner.token;
    const ready = new Set(["copy-1", "copy-2"]);
    let running = true;
    const watch = (async () => {
      while (running) {
        for (const copy of ["copy-1", "copy-2"]) {
          const fine = await call(copy, "GET", "/readyz", { timeout: 2000 }).then(a => a.status === 200, () => false);
          if (fine) ready.add(copy);
          else ready.delete(copy);
        }
        await pause(500);
      }
    })();
    const counts = { "copy-1": 0, "copy-2": 0 };
    const failed = [];
    let turn = 0;
    const end = Date.now() + 20_000;
    const worker = async n => {
      while (Date.now() < end) {
        const copies = [...ready];
        const copy = copies[turn++ % copies.length];
        const [method, path, options, status] = [
          ["GET", `/v1/docs/${doc}`, {}, 200],
          ["GET", `/v1/docs/${doc}/markdown`, {}, 200],
          ["GET", `/v1/assets/${asset}`, {}, 200],
          ["POST", "/v1/docs", { body: { title: `Load ${n}`, markdown: "Some text." } }, 201],
          ["GET", "/v1/library", {}, 200],
        ][turn % 5];
        try {
          const answer = await call(copy, method, path, { ...options, token });
          if (answer.status !== status) failed.push(`${copy} ${method} ${path}: ${answer.status} ${answer.bytes.toString().slice(0, 200)}`);
          counts[copy]++;
        } catch (error) {
          failed.push(`${copy} ${method} ${path}: ${error.cause?.code ?? error.message}`);
        }
        await pause(20);
      }
    };
    // Something slow that is running on copy 1 when it is asked to stop.
    const slow = pause(4700).then(() => call("copy-1", "GET", `/v1/docs/${doc}/export?format=pdf`, { token }));
    await Promise.all(Array.from({ length: 12 }, (_, n) => worker(n)));
    const pdf = await slow;
    if (pdf.status !== 200) failed.push(`the download that was running: ${pdf.status} ${pdf.bytes.toString().slice(0, 200)}`);
    running = false;
    await watch;
    assert.deepEqual(failed.slice(0, 5), [], `${failed.length} requests failed`);
    assert.ok(!ready.has("copy-1") && ready.has("copy-2") && counts["copy-1"] > 0);
    ok(`${counts["copy-1"] + counts["copy-2"]} requests, none failed (copy 1 answered ${counts["copy-1"]}), and a PDF that was being made arrived`);
  },

  /**
   * Saves without a pause for some seconds while the backend is stopped and started. What it said is saved must be
   * there afterwards. What it didn't answer may be there or not.
   */
  async work(seconds) {
    const token = remembered().owner.token;
    const picture = fixture("dot.png");
    const end = Date.now() + Number(seconds) * 1000;
    const docs = []; // { id, saved, tried }: the last line that was confirmed, and the last one that was sent
    const pictures = [];
    const threads = [];
    let failed = 0;
    let after = 0; // how much was confirmed after the first failure
    const save = async (status, ...request) => {
      try {
        const answer = await call("copy-1", ...request);
        if (answer.status === status) {
          if (failed) after++;
          return answer.body;
        }
        // It may say "try again", and nothing else.
        assert.equal(answer.status, 503, `${request[0]} ${request[1]}: ${answer.status} ${answer.bytes.toString().slice(0, 200)}`);
      } catch (error) {
        if (error.code === "ERR_ASSERTION") throw error;
      }
      failed++;
      await pause(200);
      return null;
    };
    const one = async worker => {
      for (let n = 0; Date.now() < end; n++) {
        const line = `Line 0 of ${worker}-${n} ünïcödé.`;
        const made = await save(201, "POST", "/v1/docs", { token, body: { title: `Work ${worker}-${n}`, markdown: line } });
        if (!made) continue;
        const doc = { id: made.id, saved: line, tried: line };
        docs.push(doc);
        for (let change = 1; change <= 3; change++) {
          doc.tried = `Line ${change} of ${worker}-${n} ünïcödé.`;
          if (!(await save(200, "PUT", `/v1/docs/${doc.id}/markdown`, { token, body: { markdown: doc.tried } }))) break;
          doc.saved = doc.tried;
        }
        const bytes = Buffer.concat([picture, Buffer.from(`${worker}-${n}`)]);
        const asset = await save(201, "POST", `/v1/docs/${doc.id}/assets`, { token, file: { bytes, name: "dot.png" } });
        if (asset) pictures.push({ id: asset.id, bytes });
        const quote = doc.saved === doc.tried ? doc.saved.slice(0, 6) : null;
        if (quote && (await save(201, "POST", `/v1/docs/${doc.id}/threads`, { token, body: { anchor: { kind: "text", quote }, body: `About ${worker}-${n}` } }))) {
          threads.push({ doc: doc.id, body: `About ${worker}-${n}` });
        }
      }
    };
    await Promise.all(Array.from({ length: 6 }, (_, n) => one(n)));
    assert.ok(failed > 0 && after > 10, `it must notice the restart and go on: ${failed} failed, ${after} saved afterwards`);
    for (const doc of docs) {
      const { markdown } = (await must(200, "copy-1", "GET", `/v1/docs/${doc.id}/markdown`, { token })).body;
      assert.ok(markdown.includes(doc.saved) || markdown.includes(doc.tried), `${doc.id} has ${markdown} instead of ${doc.saved}`);
    }
    for (const { id, bytes } of pictures) assert.deepEqual((await must(200, "copy-1", "GET", `/v1/assets/${id}`, { token })).bytes, bytes);
    for (const thread of threads) {
      assert.ok((await must(200, "copy-1", "GET", `/v1/docs/${thread.doc}/threads`, { token })).bytes.toString().includes(thread.body), `${thread.body} is gone`);
    }
    ok(`${docs.length} docs, ${pictures.length} pictures and ${threads.length} comments that were confirmed are there (${failed} requests failed meanwhile)`);
  },

  async "still-there"() {
    const { owner, friend, doc, asset } = remembered();
    assert.match((await must(200, "copy-1", "GET", `/v1/docs/${doc}/markdown`, { token: friend.token })).body.markdown, /Written on copy 1/);
    assert.deepEqual((await must(200, "copy-2", "GET", `/v1/assets/${asset}`, { token: owner.token })).bytes, fixture("dot.png"));
    ok("the doc, its sharing and its picture");
  },
};

if (!steps[step]) {
  console.error(`there is no step ${step}`);
  process.exit(2);
}
try {
  await steps[step](...args);
} catch (error) {
  console.error(`   NO  ${step}: ${error.message}`);
  process.exit(1);
}
