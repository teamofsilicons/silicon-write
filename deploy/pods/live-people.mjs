// People who write in one doc, letter by letter, programs that edit and comment, and what tells whether anything they
// wrote was lost. live-restart.mjs, live-copies.mjs and live-update.mjs share it. `use` comes first.
import http from "node:http";
import { randomInt } from "node:crypto";
import { open } from "./live-browser.mjs";
import { request, sleep, until } from "./live-stack.mjs";

export const seed = Number(process.env.SEED ?? randomInt(1, 2 ** 31));
let Y, stack;
/** Whether everybody still writes. */
let writing = true;
/** Sets the Yjs of the website and the stack of this run. */
export const use = (yjs, where) => { [Y, stack] = [yjs, where]; };
export const stopWriting = () => { writing = false; };

/** Random numbers that a seed repeats (mulberry32), one row for each person. */
export function randomness(row) {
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
/** How many checks there were, and how many of them failed. */
export const counted = () => ({ all: results.length, bad: results.filter(result => !result.good).length });
export function check(what, good, found = "") {
  results.push({ what, good });
  console.log(`${good ? "   ok  " : "   NO  "}${what}${found === "" ? "" : `: ${typeof found === "string" ? found : JSON.stringify(found)}`}`);
}
export const few = list => (list.length > 6 ? [...list.slice(0, 6), `… ${list.length} in all`] : list);

/** The parts of a doc one can write in: the text of each paragraph. */
export const paragraphs = ydoc => ydoc.getXmlFragment("default").toArray()
  .filter(block => block instanceof Y.XmlElement && block.nodeName === "paragraph")
  .map(block => block.toArray().find(part => part instanceof Y.XmlText)).filter(Boolean);
export const wordsOf = ydoc => paragraphs(ydoc).flatMap(text => text.toString().split(/\s+/)).filter(Boolean);
/** Every letter people see, with who wrote it (the Yjs client), which of their letters it is, where it stands, and what it was typed behind. */
export const letters = ydoc => paragraphs(ydoc).flatMap((text, paragraph) => {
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
export function typedBy(ydoc, client) {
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
export const written = (ydoc, { ydoc: { clientID } }) => letters(ydoc).filter(one => one.client === clientID).sort((a, b) => a.clock - b.clock).map(one => one.letter).join("");
export const everything = ydoc => ydoc.getXmlFragment("default").toString();

/** Someone with the doc open on the website. */
export class Reader {
  away = [];
  closes = [];
  closedAt = 0;
  reloads = 0;

  /** `url` is where this person's connections go; without it, to the one address. */
  constructor(name, person, row, url = stack.address.url) {
    Object.assign(this, { name, person, url, random: randomness(row) });
  }

  async open(doc) {
    this.live = await open(this.url, this.person, doc);
    this.ydoc = this.live.ydoc;
    const back = () => {
      if (!this.live.provider.synced || !this.closedAt) return;
      this.away.push({ from: this.closedAt, to: Date.now() });
      this.closedAt = 0;
    };
    const follow = () => {
      this.live.provider.on("connection-close", event => {
        this.closes.push(event?.code);
        this.closedAt ||= Date.now();
      });
      this.live.provider.on("sync", back);
    };
    follow();
    // Whoever may not write any more, but has unsaved words, gets the doc anew, over a new connection.
    this.live.on(event => {
      if (event.type !== "reloaded") return;
      this.reloads++;
      follow();
      back();
    });
    await until(`${this.name} to have the doc`, () => this.live.hasLoaded);
    return this;
  }
}

/** Someone who writes: words nobody else writes, at random places between two words, most of them letter by letter. */
export class Writer extends Reader {
  typed = new Set();
  deleted = new Set();
  /** What the service has confirmed: the page showed "saved". */
  saved = { clock: 0, words: [], deleted: [] };
  count = 0;
  /** Types nothing new until the page shows "saved". */
  resting = false;

  async open(doc) {
    await super.open(doc);
    this.live.on(event => {
      if (event.type !== "saved" || this.live.hasPendingChanges()) return;
      const clock = Y.decodeStateVector(Y.encodeStateVector(this.ydoc)).get(this.ydoc.clientID) ?? 0;
      this.saved = { clock, words: [...this.typed].filter(word => !this.deleted.has(word)), deleted: [...this.deleted] };
      this.resting = false;
    });
    return this;
  }

  /** The page asks whether everything is saved 350 ms after the last letter, and the next letter makes a late answer worthless. */
  rest() {
    this.resting = this.live.hasPendingChanges();
  }

  async write() {
    while (writing) {
      await sleep(this.random.between(20, 400));
      while (this.resting && writing) await sleep(20);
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
      this.typedAt = Date.now();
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
export class Program {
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
export function events(person, doc, after, url = stack.address.url) {
  const stream = { list: [], ended: false };
  stream.done = new Promise((done, fail) => {
    const path = `/v1/docs/${doc}/events${after ? `?after=${encodeURIComponent(after)}` : ""}`;
    stream.request = http.get(url + path, { agent: false, headers: { authorization: `Bearer ${person.token}` } }, response => {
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

/** What the database has of a doc, put together from the list of its changes alone. */
export async function stored(doc) {
  const rows = (await stack.sql(`select seq, encode(update, 'hex') from doc_updates where doc_id = '${doc}' order by seq`)).split("\n").filter(Boolean).map(row => row.split("|"));
  const ydoc = new Y.Doc({ gc: false });
  const updates = rows.map(([, hex]) => Buffer.from(hex, "hex"));
  for (const update of updates) Y.applyUpdate(ydoc, update);
  const last = Number(await stack.sql(`select seq from docs where id = '${doc}'`));
  const numbers = rows.map(([seq]) => Number(seq));
  return {
    ydoc, updates, last, changes: rows.length,
    whole: ydoc.store.pendingStructs === null && ydoc.store.pendingDs === null,
    // While somebody writes, only `noGap` is sure: the last number is asked after the changes.
    noGap: numbers.every((seq, at) => seq === numbers[0] + at) && numbers[0] <= 1,
    get inOrder() { return this.noGap && numbers.at(-1) === last; },
  };
}


/** What got an OK and isn't in this doc. */
export function notThere(ydoc, writers, programs) {
  const clocks = Y.decodeStateVector(Y.encodeStateVector(ydoc));
  const lost = [];
  for (const writer of writers) {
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
export function noticesALoss(now, writers, missing) {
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

/**
 * At the end, when everybody has stopped: every word of `writers`, `programs` and the `start` must be there exactly once,
 * and nothing else. `cut` lost their right in the middle of a word: that leaves a piece, which can stick to a word of
 * somebody else, so their letters are left out.
 */
export function wrongWords(ydoc, { writers, programs, start, cut = [] }) {
  const left = new Set(cut.map(person => person.ydoc.clientID));
  // A word with somebody else's word in the middle is counted by itself, and the other word without it.
  const apart = writers.flatMap(writer => typedBy(ydoc, writer.ydoc.clientID).apart);
  const place = one => `${one.paragraph} ${one.place}`;
  const alone = new Set(apart.flat().map(place));
  const lines = [];
  for (const one of letters(ydoc)) if (!left.has(one.client) && !alone.has(place(one))) lines[one.paragraph] = (lines[one.paragraph] ?? "") + one.letter;
  const words = [...lines.flatMap(line => line.split(" ")), ...apart.map(word => word.map(one => one.letter).join("").trim())].filter(Boolean);
  const times = new Map();
  for (const word of words) times.set(word, (times.get(word) ?? 0) + 1);
  const expected = [
    ...writers.flatMap(writer => [...writer.typed].filter(word => !writer.deleted.has(word))),
    ...programs.flatMap(program => program.sure),
    ...start,
  ];
  const wrong = expected.filter(word => times.get(word) !== 1).map(word => `${word} ${times.get(word) ?? 0} times`);
  for (const writer of writers) {
    const { whole, pieces } = typedBy(ydoc, writer.ydoc.clientID);
    wrong.push(...pieces.map(piece => `a piece "${piece}" of ${writer.name}`));
    if (whole.length !== writer.typed.size - writer.deleted.size) wrong.push(`${writer.name} typed ${writer.typed.size - writer.deleted.size} words, and ${whole.length} are there`);
  }
  const known = new Set(expected);
  wrong.push(...words.filter(word => !known.has(word)).map(word => `"${word}" that nobody wrote`));
  wrong.push(...writers.flatMap(writer => [...writer.deleted]).filter(word => times.has(word)).map(word => `${word} is back`));
  return { wrong, words: expected.length, apart: apart.length };
}
