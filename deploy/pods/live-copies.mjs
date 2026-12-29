// Live writing with two copies of the service. People and programs on both copies write in one doc, letter by letter. In
// the middle one copy is asked to stop, the other one is killed, one freezes for a while, and Postgres is away for a
// moment and breaks down once.
//
//   node deploy/pods/live-copies.mjs IMAGE
//   WRITE_API_BINARY=target/debug/write-api node deploy/pods/live-copies.mjs
//
// It ends with 0 only when every check was made and passed. SEED repeats the same people, words and pauses.
import { execFile } from "node:child_process";
import http from "node:http";
import { resolve } from "node:path";
import { promisify } from "node:util";
import { prepare } from "./live-browser.mjs";
import {
  Program, Reader, Writer, check, counted, events, everything, few, noticesALoss, notThere, randomness, seed, stopWriting, stored, use, wordsOf, written, wrongWords,
} from "./live-people.mjs";
import { Balancer, Stack, request, sleep, until } from "./live-stack.mjs";

const image = process.argv[2];
const binary = process.env.WRITE_API_BINARY && resolve(process.env.WRITE_API_BINARY);
if (!image && !binary) {
  console.error("Say which image to test: node deploy/pods/live-copies.mjs IMAGE");
  process.exit(2);
}
const WRITING = 12_000;
/** How long Postgres says nothing. Longer than Write waits for a connection to it. */
const PAUSED = 15_000;
/** How long a copy is frozen: longer than the others believe that it is there. */
const FROZEN = 45_000;
/** All checks of a complete run. Fewer means that something was left out. */
const CHECKS = 45;
/** How soon everyone must be back: the balancer needs 3 seconds to see that a copy is gone, and the longest pause is 10. */
const BACK = 16_000;
/** How soon everybody in a doc must see everybody. A page that others missed is seen when it renews itself, after 15 seconds. */
const SEEN = 2_000;
const SIDES = ["one", "two"];
const other = side => (side === "one" ? "two" : "one");

const stack = new Stack({ image, binary });
const balancer = new Balancer();
const docker = promisify(execFile).bind(null, "docker");
const middle = list => [...list].sort((a, b) => a - b)[Math.floor(list.length / 2)];

/** Opens a live connection by hand and says how the service answers. */
const knock = (url, ticket) => new Promise(done => {
  const sent = http.get(`${url}${new URL(ticket.url).pathname}?ticket=${encodeURIComponent(ticket.ticket)}`, {
    agent: false, headers: { connection: "Upgrade", upgrade: "websocket", "sec-websocket-version": "13", "sec-websocket-key": "AAAAAAAAAAAAAAAAAAAAAA==" },
  }, response => { response.resume(); done(response.statusCode); });
  sent.on("upgrade", (response, socket) => { socket.destroy(); done(response.statusCode); });
  sent.on("error", () => done(0));
});

/** A program that follows a doc. Whenever its stream ends it goes on where it was, each time at the other copy. */
class Follower {
  list = [];
  streams = 0;

  constructor(person, doc) {
    Object.assign(this, { person, doc });
    this.done = this.follow();
  }

  async follow() {
    for (let side = "two"; !this.ended; side = other(side)) {
      this.streams++;
      const stream = events(this.person, this.doc, this.list.findLast(event => event.id)?.id, balancer.url(side));
      this.stop = () => { this.ended = true; stream.request.destroy(); };
      /** Goes on with the other copy. */
      this.change = () => stream.request.destroy();
      const had = this.list;
      Object.defineProperty(this, "list", { configurable: true, get: () => [...had, ...stream.list] });
      await stream.done.catch(() => {});
      Object.defineProperty(this, "list", { configurable: true, writable: true, value: [...had, ...stream.list] });
      await sleep(300);
    }
  }

  of(type) {
    return this.list.filter(event => event.data.type === type);
  }
}

async function main() {
  console.log(`seed ${seed}`);
  use(await prepare(stack.folder), stack);
  await stack.start();
  await balancer.start();
  stack.tidy.push(() => balancer.stop());
  console.log(`Postgres ${stack.version}, ${binary ? "a program built here" : `image ${image}`}`);
  const copies = {};
  const start = async side => { copies[side] = balancer.add(await stack.copy(), side); };
  for (const side of SIDES) await start(side);

  const owner = await stack.person();
  const at = balancer.url.bind(balancer);
  const api = async (side, person, method, path, body, wanted) => {
    const answer = await request(at(side), method, path, { token: person?.token, body });
    if (answer.status !== wanted) throw new Error(`${method} ${path}: ${answer.status} ${JSON.stringify(answer.body)}`);
    return answer.body;
  };
  const doc = (await api("one", owner, "POST", "/v1/docs", { title: "Several copies", markdown: ["start0 one", "start1 two", "start2 three", "start3 four"].join("\n\n") }, 201)).id;
  const open = (await api("two", owner, "POST", "/v1/docs", { title: "For everyone", markdown: "start0" }, 201)).id;
  const invite = async role => {
    const person = await stack.person();
    person.member = (await api("one", owner, "POST", `/v1/docs/${doc}/sharing`, { to: person.id, role }, 201)).id;
    return person;
  };

  // ---------------------------------------------------------------- who is there
  const seen = person => person.live.provider.awareness.getStates();
  /** Whether all of them see each other soon, and how many each of them sees then. */
  const seeEachOther = async people => {
    const ids = people.map(person => person.ydoc.clientID);
    const good = await until("everybody to see everybody", () => people.every(person => ids.every(id => seen(person).has(id))), SEEN).then(() => true, () => false);
    return { good, counts: people.map(person => ids.filter(id => seen(person).has(id)).length) };
  };
  const guests = [owner];
  while (guests.length < 11) guests.push(await stack.person());
  for (const once of [false, true]) {
    const late = [];
    for (let n = 0; n < 10; n++) {
      const { id } = await api("one", owner, "POST", "/v1/docs", { title: "Who is there", markdown: "start0" }, 201);
      for (const guest of guests.slice(1)) await api("one", owner, "POST", `/v1/docs/${id}/sharing`, { to: guest.id, role: "editor" }, 201);
      const join = (guest, row) => new Reader(`g${row}`, guest, 70 + row, at(SIDES[row % 2])).open(id);
      const people = [];
      if (once) people.push(...await Promise.all(guests.map(join)));
      else for (const [row, guest] of guests.entries()) people.push(await join(guest, row));
      const { good, counts } = await seeEachOther(people);
      if (!good) late.push(counts);
      for (const person of people) person.live.destroy();
    }
    check(`who joins ${once ? "at once" : "one after the other"} is seen by everybody, on both copies`, late.length === 0, late.length ? { "docs where somebody was missing": late.length, "in the first": late[0] } : "10 docs with 11 people");
  }

  // ---------------------------------------------------------------- people on both copies
  const writers = [];
  for (let n = 0; n < 6; n++) writers.push(await new Writer(`w${n}`, n ? await invite("editor") : owner, n, at(SIDES[n % 2])).open(doc));
  // This one writes only now and then: with it one can see how long a word takes to the other copy.
  const slow = await new Writer("t0", await invite("editor"), 10, at("one")).open(doc);
  const removed = await new Writer("r0", await invite("editor"), 20, at("two")).open(doc);
  const demoted = await new Writer("d0", await invite("editor"), 21, at("two")).open(doc);
  const readers = [];
  for (const [n, side] of SIDES.entries()) readers.push(await new Reader(`v${n}`, await invite("viewer"), 22 + n, at(side)).open(doc));
  const staying = [...writers, slow, ...readers];

  const markdown = async side => (await api(side, owner, "GET", `/v1/docs/${doc}/markdown`, undefined, 200)).markdown;
  const comments = async side => (await api(side, owner, "GET", `/v1/docs/${doc}/threads?status=all`, undefined, 200)).threads.flatMap(thread => thread.comments.map(comment => comment.body));
  // Programs come to another copy with every request, and find there what they did just before.
  const chance = randomness(60);
  const anywhere = () => SIDES[chance.below(2)];
  const programs = [];
  for (let n = 0; n < 2; n++) {
    const person = await invite("editor");
    programs.push(new Program(`a${n}`, person, 30 + n, {
      pause: [100, 900],
      send(word) {
        const old = this.last ?? `start${n}`;
        return request(at(anywhere()), "POST", `/v1/docs/${doc}/edits`, { token: person.token, body: { edits: [{ old, new: `${old} ${word}` }] } });
      },
      stored: async word => (await markdown(anywhere())).includes(word),
    }));
  }
  const commenter = await invite("commenter");
  const talking = new Program("c0", commenter, 40, {
    pause: [200, 1500],
    send: body => request(at(anywhere()), "POST", `/v1/docs/${doc}/threads`, { token: commenter.token, body: { anchor: { quote: "start3" }, body } }),
    stored: async body => (await comments(anywhere())).includes(body),
  });
  const looked = () => [...programs, talking].reduce((sum, program) => sum + program.looked, 0);
  const follower = new Follower(owner, doc);
  await until("the event stream", () => follower.list.length > 0);
  const work = [...writers, removed, demoted].map(writer => writer.write());
  work.push(...programs.map(program => program.work()), talking.work());
  // A mistake in one of them ends the test, not only that person.
  const broken = new Promise((_, fail) => work.forEach(job => job.catch(fail)));
  broken.catch(() => {});
  const wait = ms => Promise.race([sleep(ms), broken]);
  const all = [...writers, slow, removed, demoted];
  const missing = ydoc => notThere(ydoc, all, programs);

  /** Everything that got an OK until now is in the database, while people go on. */
  async function nothingLost(when) {
    const then = [...all.map(writer => Object.create(writer, { saved: { value: writer.saved } }))];
    const sure = programs.map(program => ({ sure: [...program.sure] }));
    const said = [...talking.sure];
    const now = await stored(doc);
    const lost = notThere(now.ydoc, then, sure);
    const kept = new Set((await stack.sql(`select body from comments where doc_id = '${doc}'`)).split("\n"));
    lost.push(...said.filter(body => !kept.has(body)));
    const words = then.reduce((sum, writer) => sum + writer.saved.words.length, 0);
    check(`${when}: everything that got an OK is stored, without a gap`, lost.length === 0 && words > 0 && now.whole && now.noGap,
      lost.length ? few(lost) : `${words} words shown as saved, ${sure.reduce((sum, p) => sum + p.sure.length, 0)} edits, ${said.length} comments, ${now.changes} changes`);
    return now;
  }

  /** Waits until everybody who was connected to these copies is connected again, and what they typed meanwhile is saved. */
  async function everyoneBack(when, since) {
    const before = staying.map(person => person.away.length);
    await until("everyone to be back", () => staying.every(person => !person.closedAt && person.live.provider.synced), 60_000).catch(() => {});
    const late = staying.map(person => (person.closedAt ? Infinity : (person.away.at(-1)?.to ?? 0) - since));
    const typed = new Map(writers.map(writer => [writer, writer.typed.size]));
    // The page says "saved" only in a pause of more than 350 ms and the answer's way. Whoever types on may not see it for
    // a long time although all is stored, so each of them finishes the word and waits for it. The programs go on.
    for (const writer of writers) writer.rest();
    const saved = await until("new words to be saved", () => writers.every(writer => writer.saved.words.length + writer.saved.deleted.length >= typed.get(writer)), 20_000).then(() => true, () => false);
    for (const writer of writers) writer.resting = false;
    check(`${when}: everyone is back soon, and their words are saved`, saved && Math.max(...late) <= BACK, {
      "seconds until the last was back": Math.max(0, ...late) / 1000, reconnected: staying.filter((person, n) => person.away.length > before[n] || person.away.at(-1)?.to > since).length, saved,
    });
  }

  /** Brings people to the copy of their own side again. */
  async function spread(side) {
    for (const person of staying) if (person.url === at(side)) person.live.provider.ws?.close();
    await sleep(500);
    await until("people to be on both copies again", () => staying.every(person => !person.closedAt && person.live.provider.synced), 30_000);
  }
  /** How many connections each living copy has. Rows of a dead one stay for a minute, and count for nobody. */
  const perCopy = async () => (await stack.sql(`select count(*) from live_presence join live_copies using (copy) where doc_id = '${doc}' and state is null
    and seen_at > now() - interval '30 seconds' group by copy order by 1`)).split("\n").map(Number);
  const present = async side => (await api(side, owner, "GET", `/v1/docs/${doc}/context`, undefined, 200)).presence;

  await wait(WRITING / 2);
  const parts = await perCopy();
  check("people in one doc are on both copies", parts.length === 2 && parts.reduce((a, b) => a + b) === 11, parts);

  const took = [];
  for (let n = 0; n < 12; n++) {
    const word = await slow.word();
    await until("the word on the other copy", () => wordsOf(readers[1].ydoc).includes(word), 10_000, 5);
    took.push(Date.now() - slow.typedAt);
  }
  check("a word is on the other copy at once", middle(took) < 1000, `${middle(took)} ms in the middle, ${Math.max(...took)} ms at most`);

  const everybody = await seeEachOther([...staying, removed, demoted]);
  check("everybody sees everybody, on both copies", everybody.good, everybody.counts);
  writers[0].live.provider.awareness.setLocalStateField("cursor", { anchor: 4711 });
  const cursor = await until("the cursor", () => seen(readers[1]).get(writers[0].ydoc.clientID)?.cursor?.anchor === 4711, 5_000).then(() => true, () => false);
  const who = seen(readers[1]).get(writers[0].ydoc.clientID)?.user?.id;
  check("a cursor is seen on the other copy, with its owner's name", cursor && who === owner.id, who);
  const lists = [await present("one"), await present("two")].map(list => list.map(one => one.connection_id).sort().join());
  check("both copies say the same about who is there", lists[0] === lists[1] && lists[0].split(",").length === 11, `${lists[0].split(",").length} connections`);

  // ---------------------------------------------------------------- what else crosses over
  const ticket = await api("one", owner, "POST", `/v1/docs/${doc}/live`, undefined, 200);
  check("a ticket from one copy opens the door of the other", (await knock(at("two"), ticket)) === 101);
  const upload = await api("one", owner, "POST", "/v1/uploads", { path: `/v1/docs/${doc}/assets` }, 200);
  const pixel = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==", "base64");
  const send = side => request(at(side), "POST", new URL(upload.url).pathname + new URL(upload.url).search, {
    body: Buffer.concat([Buffer.from('--b\r\ncontent-disposition: form-data; name="file"; filename="one.png"\r\ncontent-type: image/png\r\n\r\n'), pixel, Buffer.from("\r\n--b--\r\n")]),
    headers: { "content-type": "multipart/form-data; boundary=b" },
  });
  const uploads = [(await send("two")).status, (await send("one")).status];
  check("an address for an upload works once, on any copy", uploads[0] === 201 && uploads[1] === 401, uploads);

  const page = new WebSocket(`${at("two").replace("http", "ws")}/v1/ting/live`);
  const heard = [];
  page.addEventListener("message", ({ data }) => heard.push(JSON.parse(data)));
  await until("the page's connection for notifications", () => heard[0]?.op === "ready");
  const { session_id, binding } = heard[0];
  const listen = (revision, by = binding) => request(at("one"), "POST", `/v1/docs/${open}/notifications`, { token: owner.token, body: { session_id, binding: by, revision } });
  const asked = [(await listen(1, "somebody-elses")).status, (await listen(2)).status];
  await api("one", owner, "PATCH", `/v1/docs/${open}`, { title: "Another name" }, 200);
  const hint = await until("the notification", () => heard.find(event => event.op === "tings"), 10_000).catch(() => null);
  check("a page connected to one copy hears of what happened on the other", asked[0] === 409 && asked[1] === 200 && hint?.tings[0].data.doc_id === open && hint.tings[0].data.changes.includes("meta"), hint?.tings[0].data ?? asked);
  page.close();

  await api("one", owner, "PUT", `/v1/docs/${open}/public`, { access: "view" }, 200);
  const stranger = await new Reader("p0", {}, 50, at("two")).open(open);
  await api("one", owner, "PUT", `/v1/docs/${open}/public`, { access: "none" }, 200);
  await until("the door to close", () => stranger.closes.length > 0, 5_000).catch(() => {});
  check("who reads by the link is out when the link is closed on the other copy", stranger.closes[0] === 4403, stranger.closes);
  stranger.live.destroy();

  await api("one", owner, "DELETE", `/v1/docs/${doc}/sharing/${removed.person.member}`, undefined, 204);
  await api("one", owner, "PATCH", `/v1/docs/${doc}/sharing/${demoted.person.member}`, { role: "viewer" }, 200);
  let now = await stored(doc);
  for (const person of [removed, demoted]) person.kept = written(now.ydoc, person);
  await until("the doors to close", () => removed.closes.length > 0 && demoted.live.role === "viewer", 5_000).catch(() => {});
  check("who is removed on one copy is out on the other", removed.closes[0] === 4403 && demoted.live.role === "viewer", { removed: removed.closes, demoted: demoted.live.role });
  await wait(WRITING / 2);
  now = await nothingLost("with two copies");
  const noticed = noticesALoss(now, writers, missing);
  check("the check notices one missing change, and one missing letter", noticed["without one change"] > 0 && noticed["without one letter"].includes(noticed.word), noticed);
  const searched = slow.saved.words.at(-1) ?? await slow.word();
  const finds = side => until(`search on ${side}`, async () => (await api(side, owner, "GET", `/v1/search?q=${searched}`, undefined, 200)).results.some(result => result.doc.id === doc), 15_000, 250).then(() => true, () => false);
  check("search finds a new word on both copies", (await finds("one")) && (await finds("two")));

  // ---------------------------------------------------------------- one copy is asked to stop
  console.log("--- one copy is asked to stop, and a new one takes its place");
  const quiet = staying.filter(person => person.url === at("two")).map(person => [person, person.closes.length]);
  const lookedBefore = looked();
  const wasOnOne = staying.filter(person => person.url === at("one"));
  let since = Date.now();
  const ending = stack.end(copies.one, "SIGTERM");
  // As in an update: the new one is there before the old one goes, or a moment later.
  await start("one");
  const { code, after } = await ending;
  check("asked to stop: it ends by itself, without an error", code === 0 && after < 25_000, `code ${code} after ${after} ms`);
  await everyoneBack("asked to stop", since);
  const codes = wasOnOne.map(person => person.closes[0]);
  check("asked to stop: its people were sent away with 1012, and nobody else", codes.every(code => code === 1012) && quiet.every(([person, closes]) => person.closes.length === closes), codes);
  check("asked to stop: no request was left without an answer", looked() === lookedBefore, looked() - lookedBefore);
  await wait(WRITING / 2);
  await nothingLost("asked to stop");

  // ---------------------------------------------------------------- one copy is killed
  console.log("--- one copy is killed");
  await spread("one");
  check("killed: people were on both copies before", (await perCopy()).length === 2, await perCopy());
  const lastWords = writers.filter(writer => writer.url === at("two"));
  since = Date.now();
  const killed = await stack.end(copies.two, "SIGKILL");
  check("killed: it was really killed", killed.code !== 0 && lastWords.length > 0, `${killed.code} after ${killed.after} ms`);
  await everyoneBack("killed", since);
  await nothingLost("killed");
  const ghosts = await until("only the living to be there", async () => {
    const connections = staying.length + 1; // the demoted one still reads
    return (await present("one")).length === connections;
  }, 50_000, 500).then(() => true, () => false);
  check("killed: nobody is shown who isn't there any more", ghosts, `${(await present("one")).length} connections after ${Math.round((Date.now() - since) / 1000)} s`);
  await start("two");
  await sleep(1500);
  await spread("two");

  // ---------------------------------------------------------------- one copy freezes
  console.log("--- one copy freezes, and goes on later");
  check("frozen: people were on both copies before", (await perCopy()).length === 2, await perCopy());
  // In the middle of a change, so that it holds the doc. Whether it did shows in how long the others have to wait.
  await copies.two.signal("SIGSTOP");
  since = Date.now();
  const onOne = writers.filter(writer => writer.url === at("one"));
  const typedThen = new Map(onOne.map(writer => [writer, writer.typed.size + 1]));
  const wentOn = await until("the others to go on", () => onOne.every(writer => writer.saved.words.length + writer.saved.deleted.length >= typedThen.get(writer)), 30_000).then(() => true, () => false);
  check("frozen: the others go on writing", wentOn, `their next words were saved after ${(Date.now() - since) / 1000} s`);
  await wait(Math.max(0, FROZEN - (Date.now() - since)));
  const alone = await perCopy();
  await copies.two.signal("SIGCONT");
  since = Date.now();
  check("frozen: it counted as gone meanwhile", alone.length === 1, alone);
  await everyoneBack("frozen", since);
  await nothingLost("frozen");
  await sleep(1500);
  await spread("two");

  // ---------------------------------------------------------------- Postgres is away
  console.log("--- Postgres says nothing for a while");
  check("Postgres away: people were on both copies before", (await perCopy()).length === 2, await perCopy());
  await docker(["pause", stack.container]);
  await wait(PAUSED);
  const waiting = writers.filter(writer => writer.live.hasPendingChanges()).length;
  await docker(["unpause", stack.container]);
  since = Date.now();
  check("Postgres away: pages say that new words aren't saved", waiting === writers.length, `${waiting} of ${writers.length} writers`);
  await everyoneBack("Postgres away", since);
  await nothingLost("Postgres away");

  console.log("--- Postgres breaks down");
  follower.change();
  since = Date.now();
  // One of its processes is killed: Postgres ends all connections, repairs itself, and empties the unlogged tables.
  await docker(["exec", stack.container, "sh", "-c", `kill -9 "$(psql -U postgres -d write -qAtc "select pid from pg_stat_activity where usename = 'write' limit 1")"`]);
  await until("Postgres", () => stack.sql("select 1"), 30_000, 200);
  await everyoneBack("Postgres broke down", since);
  await nothingLost("Postgres broke down");
  const again = await until("everybody to be in the table again", async () => (await perCopy()).reduce((a, b) => a + b) === staying.length + 1, 30_000, 500).then(() => true, () => false);
  check("Postgres broke down: both copies know again who is there", again && (await perCopy()).length === 2, await perCopy());

  // ---------------------------------------------------------------- at the end
  console.log("--- at the end");
  await wait(WRITING / 2);
  stopWriting();
  await Promise.race([Promise.all(work), broken]);
  await until("everything to be saved", () => [...writers, slow].every(writer => !writer.live.hasPendingChanges()), 30_000);
  for (const side of SIDES) staying.push(await new Reader(`fresh ${side}`, owner, 50, at(side)).open(doc));
  let final = await stored(doc);
  await until("everyone to have the last change", () => staying.every(person => everything(person.ydoc) === everything(final.ydoc)), 15_000).catch(() => {});
  final = await stored(doc);
  check("the list of changes has no gap and no double", final.inOrder && final.whole, `${final.changes} changes, the last is ${final.last}`);
  const text = everything(final.ydoc);
  const different = staying.filter(person => everything(person.ydoc) !== text).map(person => person.name);
  check("every client has what the database has", different.length === 0, different.length ? different : `${staying.length} clients, ${text.length} characters`);
  const served = await Promise.all(SIDES.map(async side => (await markdown(side)).split(/\s+/).filter(Boolean).join(" ")));
  check("both copies answer the same text", served.every(one => one === wordsOf(final.ydoc).join(" ")));
  const { wrong, words, apart } = wrongWords(final.ydoc, { writers: [...writers, slow], programs, cut: [removed, demoted], start: ["start0", "one", "start1", "two", "start2", "three", "start3", "four"] });
  check("every typed word is there once", wrong.length === 0, wrong.length ? few(wrong) : `${words} words, ${apart} of them with somebody else's word in the middle`);
  const said = [await comments("one"), await comments("two")];
  check("every comment is there once, on both copies", talking.sure.length > 0 && said.every(list => list.length === talking.sure.length && talking.sure.every(body => list.includes(body))), `${said[0].length} comments`);
  check("who lost their right writes nothing afterwards", [removed, demoted].every(person => written(final.ydoc, person) === person.kept && person.typed.size > person.saved.words.length), [removed, demoted].map(person => person.typed.size));

  await until("the last event", () => follower.of("document").at(-1)?.data.seq === final.last, 15_000).catch(() => {});
  const numbers = follower.of("document").map(event => event.data.seq);
  const gaps = numbers.filter((seq, n) => n && seq !== numbers[n - 1] + 1);
  const news = follower.of("comments").map(event => event.data.comment_id);
  const resets = follower.of("reset").map(event => event.data.reason);
  check("who follows the doc's events got each one once, over both copies", gaps.length + resets.length === 0 && numbers.at(-1) === final.last && follower.streams > 2 && news.length === new Set(news).size && news.length === talking.sure.length,
    { changes: numbers.length, comments: news.length, streams: follower.streams, gaps: few(gaps), resets });
  follower.stop();
  const bad = /changes are missing from a doc's list|behind what this copy has seen|a part of the program broke off/;
  const logs = await Promise.all(stack.copies.map(async copy => (await copy.log()).split("\n").filter(line => bad.test(line))));
  check("no copy noticed anything impossible", logs.flat().length === 0, few(logs.flat()));
  console.log(`${final.changes} changes; programs were left without an answer ${looked()} times`);
  for (const person of [...staying, removed, demoted]) person.live.destroy();
}

let failed;
process.on("SIGINT", () => stack.stop().then(() => process.exit(130)));
process.on("SIGTERM", () => stack.stop().then(() => process.exit(143)));
try {
  await main();
} catch (error) {
  failed = error;
  console.error(`   NO  it broke off: ${error.stack}`);
  for (const copy of stack.copies.slice(-2)) console.error(`--- copy ${copy.number}\n${(await copy.log().catch(() => "")).slice(-4000)}`);
}
const { all, bad } = counted();
if ((bad || failed) && process.env.KEEP_LOGS) for (const copy of stack.copies) console.error(`--- copy ${copy.number}\n${(await copy.log().catch(() => "")).slice(-20000)}`);
await stack.stop();
console.log(`${all - bad} of ${all} checks passed, seed ${seed}`);
process.exit(failed || bad || all !== CHECKS ? 1 : 0);
