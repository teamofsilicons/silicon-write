// Live writing survives a restart. Several people write in one doc, letter by letter, while others edit and comment
// through the API. In the middle the service is asked to stop, and later it is killed. Each time a new copy starts 30
// seconds later with nothing but the database.
//
//   node deploy/pods/live-restart.mjs IMAGE
//   WRITE_API_BINARY=target/debug/write-api node deploy/pods/live-restart.mjs
//
// It ends with 0 only when every check was made and passed. SEED repeats the same people, words and pauses; when the
// network and the disk take part, the moments still differ a little.
import http from "node:http";
import { resolve } from "node:path";
import { prepare } from "./live-browser.mjs";
import {
  Program, Reader, Writer, check, counted, events, everything, few, noticesALoss, notThere, seed, stopWriting, stored, typedBy, use, wordsOf, written, wrongWords,
} from "./live-people.mjs";
import { Stack, request, sleep, until } from "./live-stack.mjs";

const image = process.argv[2];
const binary = process.env.WRITE_API_BINARY && resolve(process.env.WRITE_API_BINARY);
if (!image && !binary) {
  console.error("Say which image to test: node deploy/pods/live-restart.mjs IMAGE");
  process.exit(2);
}
const WRITERS = 5;
const WRITING = 15_000;
const AWAY = Number(process.env.AWAY_SECONDS ?? 30) * 1000;
/** All checks of a complete run. Fewer means that something was left out. */
const CHECKS = 32;
/** How soon everyone must be back once there is a service again: the longest pause is 10 seconds. */
const BACK = 15_000;

const stack = new Stack({ image, binary });

/** Tries to open a live connection by hand and says how the service answers. */
function knock(ticket) {
  return new Promise(done => {
    const { pathname, search } = new URL(`${ticket.url}?ticket=${encodeURIComponent(ticket.ticket)}`);
    const sent = http.get(stack.address.url + pathname + search, {
      agent: false, headers: { connection: "Upgrade", upgrade: "websocket", "sec-websocket-version": "13", "sec-websocket-key": "AAAAAAAAAAAAAAAAAAAAAA==" },
    }, response => { response.resume(); done(response.statusCode); });
    sent.on("upgrade", (response, socket) => { socket.destroy(); done(response.statusCode); });
    sent.on("error", () => done(0));
  });
}

async function main() {
  console.log(`seed ${seed}`);
  use(await prepare(stack.folder), stack);
  await stack.start();
  console.log(`Postgres ${stack.version}, ${binary ? "a program built here" : `image ${image}`}`);
  let copy = await stack.copy();

  const owner = await stack.person();
  const api = async (person, method, path, body, wanted) => {
    const answer = await request(stack.address.url, method, path, { token: person?.token, body });
    if (answer.status !== wanted) throw new Error(`${method} ${path}: ${answer.status} ${JSON.stringify(answer.body)}`);
    return answer.body;
  };
  const create = async (title, markdown) => (await api(owner, "POST", "/v1/docs", { title, markdown }, 201)).id;
  const doc = await create("Restart", ["start0 one", "start1 two", "start2 three", "start3 four"].join("\n\n"));
  const small = await create("Searched after a restart", "start0");
  const invite = async (role, where = doc) => {
    const person = await stack.person();
    person.member = (await api(owner, "POST", `/v1/docs/${where}/sharing`, { to: person.id, role }, 201)).id;
    return person;
  };

  const writers = [];
  for (let n = 0; n < WRITERS; n++) writers.push(await new Writer(`w${n}`, n ? await invite("editor") : owner, n).open(doc));
  const removed = await new Writer("r0", await invite("editor"), 20).open(doc);
  const demoted = await new Writer("d0", await invite("editor"), 21).open(doc);
  const reader = await new Reader("v0", await invite("viewer"), 22).open(doc);
  const shutOut = await new Reader("x0", await invite("viewer"), 23).open(doc);
  const inSmall = await new Writer("s0", owner, 24).open(small);

  const markdown = async () => (await api(owner, "GET", `/v1/docs/${doc}/markdown`, undefined, 200)).markdown;
  const threads = async () => (await api(owner, "GET", `/v1/docs/${doc}/threads?status=all`, undefined, 200)).threads;
  const comments = async () => (await threads()).flatMap(thread => thread.comments.map(comment => comment.body));
  const programs = [];
  for (let n = 0; n < 2; n++) {
    const person = await invite("editor");
    programs.push(new Program(`a${n}`, person, 30 + n, {
      pause: [100, 900],
      send(word) {
        const old = this.last ?? `start${n}`;
        return request(stack.address.url, "POST", `/v1/docs/${doc}/edits`, { token: person.token, body: { edits: [{ old, new: `${old} ${word}` }] } });
      },
      stored: async word => (await markdown()).includes(word),
    }));
  }
  const commenter = await invite("commenter");
  const talking = new Program("c0", commenter, 40, {
    pause: [200, 1500],
    send: body => request(stack.address.url, "POST", `/v1/docs/${doc}/threads`, { token: commenter.token, body: { anchor: { quote: "start3" }, body } }),
    stored: async body => (await comments()).includes(body),
  });
  const everyone = [...writers, removed, demoted, reader, shutOut, inSmall];
  const work = [...writers, removed, demoted].map(writer => writer.write());
  work.push(...programs.map(program => program.work()), talking.work());
  // A mistake in one of them ends the test, not only that person.
  const broken = new Promise((_, fail) => work.forEach(job => job.catch(fail)));
  broken.catch(() => {});
  const wait = ms => Promise.race([sleep(ms), broken]);

  const missing = ydoc => notThere(ydoc, [...writers, removed, demoted], programs);

  /** Checks what the database has while nobody can send it anything. */
  async function nothingLost(when) {
    const now = await stored(doc);
    check(`${when}: the list of changes has no gap and no double`, now.inOrder && now.whole, `${now.changes} changes, the last is ${now.last}`);
    const lost = missing(now.ydoc);
    const said = new Set((await stack.sql(`select body from comments where doc_id = '${doc}'`)).split("\n"));
    lost.push(...talking.sure.filter(body => !said.has(body)));
    const sure = [...writers, removed, demoted].reduce((sum, writer) => sum + writer.saved.words.length, 0);
    check(`${when}: everything that got an OK is stored`, lost.length === 0 && sure > 0,
      lost.length ? few(lost) : `${sure} words shown as saved, ${programs.reduce((sum, p) => sum + p.sure.length, 0)} edits, ${talking.sure.length} comments`);
    return now;
  }

  /** Waits while there is no service, then starts a new one and waits until everyone is back. */
  async function comeBack(when, gone, wordInSmall) {
    const waiting = writers.filter(writer => writer.live.hasPendingChanges() && !writer.live.provider.wsconnected).length;
    check(`${when}: the page says that new words aren't saved yet`, waiting === writers.length, `${waiting} of ${writers.length} writers`);
    await wait(Math.max(0, AWAY - (Date.now() - gone)));
    const unsaved = writers.reduce((sum, writer) => sum + [...writer.typed].filter(word => !writer.saved.words.includes(word) && !writer.saved.deleted.includes(word)).length, 0);
    copy = await stack.copy();
    const ready = Date.now();
    const expected = everyone.filter(person => !person.out);
    await until("everyone to be back", () => expected.every(person => !person.closedAt), 60_000).catch(() => {});
    const late = expected.map(person => ({ name: person.name, ms: (person.closedAt ? Infinity : person.away.at(-1).to) - ready }));
    const longest = Math.max(...expected.map(person => (person.closedAt ? Infinity : person.away.at(-1).to - person.away.at(-1).from)));
    check(`${when}: everyone is back soon`, late.every(({ ms }) => ms <= BACK), {
      "longest away in s": longest / 1000, "s after the service was there": Math.max(...late.map(({ ms }) => ms)) / 1000,
      "words typed meanwhile": unsaved, tries: Math.max(...expected.map(person => person.closes.length)),
    });
    const found = await until("search", async () => {
      const { results: docs } = await api(owner, "GET", `/v1/search?q=${wordInSmall}`, undefined, 200);
      return docs.some(result => result.doc.id === small);
    }, 20_000, 250).catch(() => false);
    check(`${when}: search finds what was written just before`, found);
  }

  /** An event cursor from before goes on where it was: every change once, in order. */
  async function cursorGoesOn(when, before) {
    const after = events(reader.person, doc, before);
    const from = Number(before.match(/\.(\d+):\d+$/)[1]);
    const seqs = () => after.list.filter(event => event.data.type === "document").map(event => event.data.seq);
    await until("the next events", () => seqs().length > 2 || after.list.some(event => event.data.type === "reset")).catch(() => {});
    const strange = after.list.filter(event => ["reset", "snapshot"].includes(event.data.type)).map(event => event.data.reason ?? event.data.type);
    check(`${when}: an event cursor from before goes on without a gap`, strange.length === 0 && seqs().length > 2 && seqs().every((seq, at) => seq === from + 1 + at), strange.length ? strange : `after ${from} come ${few(seqs())}`);
    return after;
  }

  let stream = events(reader.person, doc);
  await wait(WRITING);

  // ---------------------------------------------------------------- asked to stop
  console.log("--- SIGTERM");
  const ticket = await api(owner, "POST", `/v1/docs/${doc}/live`, undefined, 200);
  const wordBeforeStop = await inSmall.word();
  await until("the word to be saved", () => inSmall.saved.words.includes(wordBeforeStop));
  let ending = stack.end(copy, "SIGTERM");
  await sleep(700);
  const refused = [await knock(ticket), (await request(stack.address.url, "GET", `/v1/docs/${doc}/events`, { token: reader.person.token }).catch(() => ({ status: 0 }))).status];
  const { code, after } = await ending;
  let gone = Date.now();
  check("SIGTERM: it ends by itself, without an error", code === 0 && after < 25_000, `code ${code} after ${after} ms`);
  check("SIGTERM: a new live connection and a new event stream get 503", refused.every(status => status === 503), refused);
  const codes = everyone.map(person => person.closes[0]);
  check("SIGTERM: every live connection was closed with 1012", codes.every(code => code === 1012), codes);
  const lastEvent = stream.list.at(-1)?.data;
  check("SIGTERM: the event stream says that it ends", stream.ended && lastEvent?.type === "reconnect" && lastEvent.reason === "restarting", lastEvent);
  let before = await nothingLost("SIGTERM");
  const noticed = noticesALoss(before, writers, missing);
  check("the check notices one missing change, and one missing letter", noticed["without one change"] > 0 && String(noticed["without one letter"]) === noticed.word, noticed);
  // Somebody loses their place in the doc while there is no service.
  await stack.sql(`delete from shares where doc_id = '${doc}' and account_uuid = '${removed.person.uuid}'`);
  removed.out = true;
  removed.kept = written(before.ydoc, removed);
  await comeBack("SIGTERM", gone, wordBeforeStop);
  let cursor = stream.list.findLast(event => event.id)?.id;
  stream = await cursorGoesOn("SIGTERM", cursor);
  await wait(WRITING);

  // ---------------------------------------------------------------- killed
  console.log("--- SIGKILL");
  await api(owner, "DELETE", `/v1/docs/${doc}/sharing/${shutOut.person.member}`, undefined, 204);
  shutOut.out = true;
  const wordBeforeKill = await inSmall.word();
  await until("the word to be saved", () => inSmall.saved.words.includes(wordBeforeKill), 20_000, 1);
  const killed = await stack.end(copy, "SIGKILL");
  gone = Date.now();
  check("SIGKILL: it was really killed", killed.code !== 0, `${killed.code} after ${killed.after} ms`);
  check("SIGKILL: search didn't know the last word yet", (await stack.sql(`select plain_text not like '%${wordBeforeKill}%' from docs where id = '${small}'`)) === "t");
  before = await nothingLost("SIGKILL");
  await stack.sql(`update shares set role = 'viewer' where doc_id = '${doc}' and account_uuid = '${demoted.person.uuid}'`);
  demoted.kept = written(before.ydoc, demoted);
  await comeBack("SIGKILL", gone, wordBeforeKill);
  cursor = stream.list.findLast(event => event.id)?.id;
  stream = await cursorGoesOn("SIGKILL", cursor);
  await wait(WRITING);

  // ---------------------------------------------------------------- at the end
  console.log("--- at the end");
  stopWriting();
  await Promise.race([Promise.all(work), broken]);
  await until("everything to be saved", () => writers.every(writer => !writer.live.hasPendingChanges()), 30_000);
  const same = [...writers, reader];
  let final = await stored(doc);
  await until("everyone to have the last change", () => same.every(person => everything(person.ydoc) === everything(final.ydoc)), 15_000).catch(() => {});
  const compare = async when => {
    final = await stored(doc);
    check(`${when}: the list of changes has no gap and no double`, final.inOrder && final.whole, `${final.changes} changes, the last is ${final.last}`);
    const fresh = await new Reader("fresh", owner, 50).open(doc);
    const text = everything(final.ydoc);
    const other = [...same, fresh].filter(person => everything(person.ydoc) !== text).map(person => person.name);
    fresh.live.destroy();
    check(`${when}: every client has what the database has`, other.length === 0, other.length ? other : `${same.length + 1} clients, ${text.length} characters`);
    const served = (await markdown()).split(/\s+/).filter(Boolean);
    check(`${when}: the service answers the same text`, served.join(" ") === wordsOf(final.ydoc).join(" "), `${served.length} words`);
  };
  await compare("all three times together");
  const { wrong, words, apart } = wrongWords(final.ydoc, { writers, programs, cut: [removed, demoted], start: ["start0", "one", "start1", "two", "start2", "three", "start3", "four"] });
  check("every typed word is there once", wrong.length === 0, wrong.length ? few(wrong) : `${words} words, ${apart} of them with somebody else's word in the middle`);
  const said = await comments();
  check("every comment is there once", talking.sure.length > 0 && said.length === talking.sure.length && new Set(said).size === said.length && talking.sure.every(body => said.includes(body)), `${said.length} comments`);

  const keptOut = person => person.typed.size - person.deleted.size - typedBy(final.ydoc, person.ydoc.clientID).whole.length;
  const newest = writers[1].saved.words.at(-1);
  check("who was removed while the service was away writes nothing afterwards", written(final.ydoc, removed) === removed.kept && keptOut(removed) > 0, `${keptOut(removed)} later words kept out`);
  check("who was removed reads nothing afterwards", Boolean(removed.closedAt) && Boolean(shutOut.closedAt) && !wordsOf(removed.ydoc).includes(newest) && !wordsOf(shutOut.ydoc).includes(newest));
  check("only who lost the right to write got the doc anew", demoted.reloads === 1 && everyone.every(person => person === demoted || person.reloads === 0), everyone.map(person => `${person.name}: ${person.reloads}`).join(", "));
  check("who became a viewer while the service was away writes nothing afterwards", written(final.ydoc, demoted) === demoted.kept && keptOut(demoted) > 0 && demoted.live.role === "viewer", `${keptOut(demoted)} later words kept out`);
  const ticketFor = person => request(stack.address.url, "POST", `/v1/docs/${doc}/live`, { token: person.token });
  const statuses = [(await ticketFor(removed.person)).status, (await ticketFor(shutOut.person)).status];
  check("who was removed gets no new ticket", statuses.every(status => status === 404 || status === 403), statuses);

  // What was in memory all the time must be what the next copy reads.
  await stack.end(copy, "SIGTERM");
  copy = await stack.copy();
  await until("everyone to be back", () => same.every(person => !person.closedAt), 30_000);
  await compare("after one more restart");
  const looked = [...programs, talking].reduce((sum, program) => sum + program.looked, 0);
  console.log(`${final.changes} changes; programs were left without an answer ${looked} times`);
  stream.request.destroy();
  for (const person of everyone) person.live.destroy();
}

let failed;
process.on("SIGINT", () => stack.stop().then(() => process.exit(130)));
process.on("SIGTERM", () => stack.stop().then(() => process.exit(143)));
try {
  await main();
} catch (error) {
  failed = error;
  console.error(`   NO  it broke off: ${error.stack}`);
  for (const copy of stack.copies.slice(-1)) console.error((await copy.log().catch(() => "")).slice(-4000));
}
const { all, bad } = counted();
if ((bad || failed) && process.env.KEEP_LOGS) for (const copy of stack.copies) console.error(`--- copy ${copy.number}\n${(await copy.log().catch(() => "")).slice(-20000)}`);
await stack.stop();
console.log(`${all - bad} of ${all} checks passed, seed ${seed}`);
process.exit(failed || bad || all !== CHECKS ? 1 : 0);
