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
import { randomInt } from "node:crypto";
import { resolve } from "node:path";
import { open, prepare } from "./live-browser.mjs";
import { Stack, request, sleep, until } from "./live-stack.mjs";

const image = process.argv[2];
const binary = process.env.WRITE_API_BINARY && resolve(process.env.WRITE_API_BINARY);
if (!image && !binary) {
  console.error("Say which image to test: node deploy/pods/live-restart.mjs IMAGE");
  process.exit(2);
}
const seed = Number(process.env.SEED ?? randomInt(1, 2 ** 31));
const WRITERS = 5;
const WRITING = 15_000;
const AWAY = Number(process.env.AWAY_SECONDS ?? 30) * 1000;
/** All checks of a complete run. Fewer means that something was left out. */
const CHECKS = 31;
/** How soon everyone must be back once there is a service again: the longest pause is 10 seconds. */
const BACK = 15_000;

/** Random numbers that a seed repeats (mulberry32), one row for each person. */
function randomness(row) {
  let a = (seed + row * 0x9e3779b9) >>> 0;
  const next = () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
  };
  return { next, below: n => Math.floor(next() * n), between: (low, high) => low + next() * (high - low) };
}

const results = [];
function check(what, good, found = "") {
  results.push({ what, good });
  console.log(`${good ? "   ok  " : "   NO  "}${what}${found === "" ? "" : `: ${typeof found === "string" ? found : JSON.stringify(found)}`}`);
}
const few = list => (list.length > 6 ? [...list.slice(0, 6), `… ${list.length} in all`] : list);

const stack = new Stack({ image, binary });
let Y;
let writing = true;

/** The parts of a doc one can write in: the text of each paragraph. */
const paragraphs = ydoc => ydoc.getXmlFragment("default").toArray()
  .filter(block => block instanceof Y.XmlElement && block.nodeName === "paragraph")
  .map(block => block.toArray().find(part => part instanceof Y.XmlText)).filter(Boolean);
const wordsOf = ydoc => paragraphs(ydoc).flatMap(text => text.toString().split(/\s+/)).filter(Boolean);
/** Every letter people see, with who wrote it (the Yjs client), which of their letters it is, where it stands, and what it was typed behind. */
const letters = ydoc => paragraphs(ydoc).flatMap((text, paragraph) => {
  const found = [];
  for (let item = text._start; item; item = item.right) {
    if (item.deleted || typeof item.content.str !== "string") continue;
    [...item.content.str].forEach((letter, at) => found.push({ letter, client: item.id.client, clock: item.id.clock + at, paragraph, behind: at ? null : item.origin }));
  }
  return found.map((one, place) => ({ ...one, place }));
});
/**
 * The words one person typed, letter by letter in the order of typing. Spaces alone don't tell: while two people type at
 * the same place, the beginning of one's word sticks to the other's word until the rest of it arrives. A word is whole
 * when all its letters and its space came from this person and stand side by side; anything else is a piece.
 * One thing may come between them: when the next word is deleted while somebody types right before it, Yjs puts the next
 * letter behind the deleted word, and a word that somebody else just typed there stands in the middle. No letter is lost
 * then. `apart` has the letters of these words.
 */
function typedBy(ydoc, client) {
  const [whole, pieces, apart] = [[], [], []];
  let word = [];
  let between = false;
  const piece = () => { if (word.length) pieces.push(word.map(one => one.letter).join("")); word = []; between = false; };
  for (const one of letters(ydoc).filter(one => one.client === client).sort((a, b) => a.clock - b.clock)) {
    const last = word.at(-1);
    if (last && (one.clock !== last.clock + 1 || one.paragraph !== last.paragraph || one.place <= last.place)) piece();
    else if (last && one.place !== last.place + 1) {
      if (one.behind && Y.getItem(ydoc.store, one.behind).deleted) between = true;
      else piece();
    }
    if (one.letter !== " ") {
      word.push(one);
    } else if (word.length) {
      whole.push(word.map(one => one.letter).join(""));
      if (between) apart.push([...word, one]);
      [word, between] = [[], false];
    } else {
      pieces.push(" ");
    }
  }
  piece();
  return { whole, pieces, apart };
}
/** All letters of one person, in the order of typing. */
const written = (ydoc, { ydoc: { clientID } }) => letters(ydoc).filter(one => one.client === clientID).sort((a, b) => a.clock - b.clock).map(one => one.letter).join("");
const everything = ydoc => ydoc.getXmlFragment("default").toString();

/** Someone with the doc open on the website. */
class Reader {
  away = [];
  closes = [];
  closedAt = 0;

  constructor(name, person, row) {
    Object.assign(this, { name, person, random: randomness(row) });
  }

  async open(doc) {
    this.live = await open(stack.address.url, this.person, doc);
    this.ydoc = this.live.ydoc;
    this.live.provider.on("connection-close", event => {
      this.closes.push(event?.code);
      this.closedAt ||= Date.now();
    });
    this.live.provider.on("sync", synced => {
      if (!synced || !this.closedAt) return;
      this.away.push({ from: this.closedAt, to: Date.now() });
      this.closedAt = 0;
    });
    await until(`${this.name} to have the doc`, () => this.live.hasLoaded);
    return this;
  }
}

/** Someone who writes: words nobody else writes, at random places between two words, most of them letter by letter. */
class Writer extends Reader {
  typed = new Set();
  deleted = new Set();
  /** What the service has confirmed: the page showed "saved". */
  saved = { clock: 0, words: [], deleted: [] };
  count = 0;

  async open(doc) {
    await super.open(doc);
    this.live.on(event => {
      if (event.type !== "saved" || this.live.hasPendingChanges()) return;
      const clock = Y.decodeStateVector(Y.encodeStateVector(this.ydoc)).get(this.ydoc.clientID) ?? 0;
      this.saved = { clock, words: [...this.typed].filter(word => !this.deleted.has(word)), deleted: [...this.deleted] };
    });
    return this;
  }

  async write() {
    while (writing) {
      await sleep(this.random.between(20, 400));
      const own = [...this.typed].filter(word => !this.deleted.has(word));
      if (own.length > 5 && this.random.next() < 0.1) this.remove(own[this.random.below(own.length)]);
      else await this.word();
    }
  }

  async word(word = `${this.name}n${String(++this.count).padStart(4, "0")}`) {
    const texts = paragraphs(this.ydoc);
    const text = texts[this.random.below(texts.length)];
    const now = text.toString();
    const places = [0, ...[...now].flatMap((letter, at) => (letter === " " ? [at + 1] : []))];
    let at = places[this.random.below(places.length)];
    const typing = this.random.next() < 0.7;
    for (const part of typing ? `${word} ` : [`${word} `]) {
      text.insert(at, part);
      // Others write before this place meanwhile: remember it by the letter to its left, not by its number.
      const here = Y.createRelativePositionFromTypeIndex(text, at + part.length, -1);
      if (typing) await sleep(this.random.between(5, 60));
      at = Y.createAbsolutePositionFromRelativePosition(here, this.ydoc).index;
    }
    this.typed.add(word);
    return word;
  }

  remove(word) {
    for (const text of paragraphs(this.ydoc)) {
      const at = text.toString().indexOf(`${word} `);
      if (at < 0) continue;
      text.delete(at, word.length + 1);
      this.deleted.add(word);
      return;
    }
  }
}

/** A program that edits or comments through the API. When an answer is missing it looks before it tries again. */
class Program {
  sure = [];
  looked = 0;

  constructor(name, person, row, { send, stored, pause }) {
    Object.assign(this, { name, person, random: randomness(row), send, stored, pause });
  }

  async work() {
    for (let n = 1; writing; n++) {
      await sleep(this.random.between(...this.pause));
      const made = `${this.name}n${String(n).padStart(4, "0")}`;
      await this.once(made);
      this.last = made;
    }
  }

  async once(made) {
    while (true) {
      const answer = await this.send(made).catch(() => null);
      if (answer?.status === 200 || answer?.status === 201) return this.sure.push(made);
      if (answer && answer.status < 500) throw new Error(`${this.name}: ${answer.status} ${JSON.stringify(answer.body)}`);
      // Nobody said whether it was stored.
      this.looked++;
      if (await until(`${this.name} to look`, async () => (await this.stored(made)) ? "yes" : "no", 90_000, 500) === "yes") return this.sure.push(made);
    }
  }
}

/** Reads a doc's event stream until it ends. */
function events(person, doc, after) {
  const stream = { list: [], ended: false };
  stream.done = new Promise((done, fail) => {
    const path = `/v1/docs/${doc}/events${after ? `?after=${encodeURIComponent(after)}` : ""}`;
    stream.request = http.get(stack.address.url + path, { agent: false, headers: { authorization: `Bearer ${person.token}` } }, response => {
      stream.status = response.statusCode;
      let text = "";
      response.setEncoding("utf8").on("data", part => {
        text += part;
        for (let end; (end = text.indexOf("\n\n")) >= 0; text = text.slice(end + 2)) {
          const lines = text.slice(0, end).split("\n");
          const value = key => lines.filter(line => line.startsWith(`${key}:`)).map(line => line.slice(key.length + 1).trim()).join("\n");
          if (value("data")) stream.list.push({ id: value("id"), event: value("event"), data: JSON.parse(value("data")) });
        }
      });
      response.on("error", () => {});
      response.on("close", () => { stream.ended = true; done(); });
    }).on("error", fail);
  });
  stream.done.catch(() => { stream.ended = true; });
  return stream;
}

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

/** What the database has of a doc, put together from the list of its changes alone. */
async function stored(doc) {
  const rows = (await stack.sql(`select seq, encode(update, 'hex') from doc_updates where doc_id = '${doc}' order by seq`)).split("\n").filter(Boolean).map(row => row.split("|"));
  const ydoc = new Y.Doc({ gc: false });
  const updates = rows.map(([, hex]) => Buffer.from(hex, "hex"));
  for (const update of updates) Y.applyUpdate(ydoc, update);
  const last = Number(await stack.sql(`select seq from docs where id = '${doc}'`));
  const numbers = rows.map(([seq]) => Number(seq));
  return {
    ydoc, updates, last, changes: rows.length,
    whole: ydoc.store.pendingStructs === null && ydoc.store.pendingDs === null,
    inOrder: numbers.every((seq, at) => seq === numbers[0] + at) && numbers.at(-1) === last && numbers[0] <= 1,
  };
}

async function main() {
  console.log(`seed ${seed}`);
  Y = await prepare(stack.folder);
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

  /** What got an OK and isn't in this doc. */
  function missing(ydoc) {
    const clocks = Y.decodeStateVector(Y.encodeStateVector(ydoc));
    const lost = [];
    for (const writer of [...writers, removed, demoted]) {
      if ((clocks.get(writer.ydoc.clientID) ?? 0) < writer.saved.clock) lost.push(`letters of ${writer.name}`);
      const there = new Set(typedBy(ydoc, writer.ydoc.clientID).whole);
      lost.push(...writer.saved.words.filter(word => !there.has(word) && !writer.deleted.has(word)));
      lost.push(...writer.saved.deleted.filter(word => there.has(word)).map(word => `${word} is back`));
    }
    // A program sends each word in one piece, and no two words are alike.
    const text = paragraphs(ydoc).join("\n");
    for (const program of programs) lost.push(...program.sure.filter(word => text.split(word).length !== 2));
    return lost;
  }

  /** The check above must notice when a single stored change, or a single letter, is not there. */
  function noticesALoss(now) {
    const writer = writers.find(one => one.saved.words.some(word => !one.deleted.has(word)));
    const word = writer.saved.words.findLast(word => !writer.deleted.has(word));
    const first = letters(now.ydoc).filter(one => one.client === writer.ydoc.clientID).find((one, at, own) => own.slice(at, at + word.length).map(one => one.letter).join("") === word);
    const without = new Y.Doc({ gc: false });
    const change = now.updates.findIndex(update => Y.decodeUpdate(update).structs.some(({ id, length }) =>
      id.client === first.client && id.clock <= first.clock + 1 && first.clock + 1 < id.clock + length));
    now.updates.forEach((update, at) => { if (at !== change) Y.applyUpdate(without, update); });
    const shorter = new Y.Doc({ gc: false });
    for (const update of now.updates) Y.applyUpdate(shorter, update);
    const one = letters(shorter).find(one => one.client === first.client && one.clock === first.clock + 1);
    paragraphs(shorter)[one.paragraph].delete(one.place, 1);
    return { word, "without one change": missing(without).length, "without one letter": missing(shorter) };
  }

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

  /** An event cursor from before starts anew, and says why. */
  async function cursorStartsAnew(when, before) {
    const after = events(reader.person, doc, before);
    await until("the first event", () => after.list.length > 0);
    const [first] = after.list;
    check(`${when}: an event cursor from before answers reset`, first.data.type === "reset" && first.data.reason === "room_recreated" && Boolean(first.data.context?.markdown),
      { type: first.data.type, reason: first.data.reason });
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
  const noticed = noticesALoss(before);
  check("the check notices one missing change, and one missing letter", noticed["without one change"] > 0 && String(noticed["without one letter"]) === noticed.word, noticed);
  // Somebody loses their place in the doc while there is no service.
  await stack.sql(`delete from shares where doc_id = '${doc}' and account_uuid = '${removed.person.uuid}'`);
  removed.out = true;
  removed.kept = written(before.ydoc, removed);
  await comeBack("SIGTERM", gone, wordBeforeStop);
  let cursor = stream.list.findLast(event => event.id)?.id;
  stream = await cursorStartsAnew("SIGTERM", cursor);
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
  stream = await cursorStartsAnew("SIGKILL", cursor);
  await wait(WRITING);

  // ---------------------------------------------------------------- at the end
  console.log("--- at the end");
  writing = false;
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
  // Whoever lost their right in the middle of a word leaves a piece of it, and it can stick to a word of somebody else.
  const cut = new Set([removed, demoted].map(person => person.ydoc.clientID));
  // A word with somebody else's word in the middle is counted by itself, and the other word without it.
  const apart = writers.flatMap(writer => typedBy(final.ydoc, writer.ydoc.clientID).apart);
  const place = one => `${one.paragraph} ${one.place}`;
  const counted = new Set(apart.flat().map(place));
  const lines = [];
  for (const one of letters(final.ydoc)) if (!cut.has(one.client) && !counted.has(place(one))) lines[one.paragraph] = (lines[one.paragraph] ?? "") + one.letter;
  const words = [...lines.flatMap(line => line.split(" ")), ...apart.map(word => word.map(one => one.letter).join("").trim())].filter(Boolean);
  const times = new Map();
  for (const word of words) times.set(word, (times.get(word) ?? 0) + 1);
  const expected = [
    ...writers.flatMap(writer => [...writer.typed].filter(word => !writer.deleted.has(word))),
    ...programs.flatMap(program => program.sure),
    ...["start0", "one", "start1", "two", "start2", "three", "start3", "four"],
  ];
  const wrong = expected.filter(word => times.get(word) !== 1).map(word => `${word} ${times.get(word) ?? 0} times`);
  for (const writer of writers) {
    const { whole, pieces } = typedBy(final.ydoc, writer.ydoc.clientID);
    wrong.push(...pieces.map(piece => `a piece "${piece}" of ${writer.name}`));
    if (whole.length !== writer.typed.size - writer.deleted.size) wrong.push(`${writer.name} typed ${writer.typed.size - writer.deleted.size} words, and ${whole.length} are there`);
  }
  const known = new Set(expected);
  const strange = words.filter(word => !known.has(word));
  const back = writers.flatMap(writer => [...writer.deleted]).filter(word => times.has(word));
  check("every typed word is there once", wrong.length + strange.length + back.length === 0, wrong.length + strange.length + back.length ? few([...wrong, ...strange, ...back]) : `${expected.length} words, ${apart.length} of them with somebody else's word in the middle`);
  const said = await comments();
  check("every comment is there once", talking.sure.length > 0 && said.length === talking.sure.length && new Set(said).size === said.length && talking.sure.every(body => said.includes(body)), `${said.length} comments`);

  const keptOut = person => person.typed.size - person.deleted.size - typedBy(final.ydoc, person.ydoc.clientID).whole.length;
  const newest = writers[1].saved.words.at(-1);
  check("who was removed while the service was away writes nothing afterwards", written(final.ydoc, removed) === removed.kept && keptOut(removed) > 0, `${keptOut(removed)} later words kept out`);
  check("who was removed reads nothing afterwards", Boolean(removed.closedAt) && Boolean(shutOut.closedAt) && !wordsOf(removed.ydoc).includes(newest) && !wordsOf(shutOut.ydoc).includes(newest));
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
const bad = results.filter(result => !result.good).length;
if ((bad || failed) && process.env.KEEP_LOGS) for (const copy of stack.copies) console.error(`--- copy ${copy.number}\n${(await copy.log().catch(() => "")).slice(-20000)}`);
await stack.stop();
console.log(`${results.length - bad} of ${results.length} checks passed, seed ${seed}`);
process.exit(failed || bad || results.length !== CHECKS ? 1 : 0);
