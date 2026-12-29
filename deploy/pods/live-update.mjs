// An update while people write. The version before runs with its own tables; `migrate` of the new version runs next to it;
// then a new copy starts beside the old one, people write on both for a while, and the old one is asked to stop.
//
//   node deploy/pods/live-update.mjs OLD_IMAGE NEW_IMAGE
//
// It ends with 0 only when every check was made and passed. SEED repeats the same people, words and pauses.
import { prepare } from "./live-browser.mjs";
import { Program, Reader, Writer, check, counted, everything, few, notThere, seed, stopWriting, stored, use, wordsOf, wrongWords } from "./live-people.mjs";
import { Balancer, Stack, request, sleep, until } from "./live-stack.mjs";

const [, , before, after] = process.argv;
if (!after) {
  console.error("Say which images to test: node deploy/pods/live-update.mjs OLD_IMAGE NEW_IMAGE");
  process.exit(2);
}
/** How long the old and the new one run side by side. */
const TOGETHER = Number(process.env.TOGETHER_SECONDS ?? 20) * 1000;
/** All checks of a complete run. */
const CHECKS = 13;
const stack = new Stack({ image: before });
const balancer = new Balancer();

async function main() {
  console.log(`seed ${seed}`);
  use(await prepare(stack.folder), stack);
  await stack.start();
  await balancer.start();
  stack.tidy.push(() => balancer.stop());
  const old = balancer.add(await stack.copy(), "one");
  const at = balancer.url.bind(balancer);
  const owner = await stack.person();
  const api = async (side, person, method, path, body, wanted) => {
    const answer = await request(at(side), method, path, { token: person?.token, body });
    if (answer.status !== wanted) throw new Error(`${method} ${path}: ${answer.status} ${JSON.stringify(answer.body)}`);
    return answer.body;
  };
  const doc = (await api("one", owner, "POST", "/v1/docs", { title: "An update", markdown: ["start0 one", "start1 two", "start2 three"].join("\n\n") }, 201)).id;
  const invite = async role => {
    const person = await stack.person();
    await api("one", owner, "POST", `/v1/docs/${doc}/sharing`, { to: person.id, role }, 201);
    return person;
  };
  const side = n => (n % 2 ? "two" : "one");
  const writers = [];
  for (let n = 0; n < 6; n++) writers.push(await new Writer(`w${n}`, n ? await invite("editor") : owner, n, at(side(n))).open(doc));
  const programs = [];
  for (let n = 0; n < 2; n++) {
    const person = await invite("editor");
    programs.push(new Program(`a${n}`, person, 30 + n, {
      pause: [100, 900],
      send(word) {
        const last = this.last ?? `start${n}`;
        return request(at(side(n)), "POST", `/v1/docs/${doc}/edits`, { token: person.token, body: { edits: [{ old: last, new: `${last} ${word}` }] } });
      },
      stored: async word => wordsOf((await stored(doc)).ydoc).includes(word),
    }));
  }
  const work = [...writers.map(writer => writer.write()), ...programs.map(program => program.work())];
  const broken = new Promise((_, fail) => work.forEach(job => job.catch(fail)));
  broken.catch(() => {});
  const wait = ms => Promise.race([sleep(ms), broken]);
  const progress = () => ({ typed: writers.map(writer => writer.typed.size), saved: writers.map(writer => writer.saved.words.length), edits: programs.map(program => program.sure.length), closes: writers.map(writer => writer.closes.join(" ")) });

  /** Everything that got an OK until now is in the database, while people go on. */
  async function nothingLost(when) {
    const then = writers.map(writer => Object.create(writer, { saved: { value: writer.saved } }));
    const sure = programs.map(program => ({ sure: [...program.sure] }));
    const now = await stored(doc);
    const lost = notThere(now.ydoc, then, sure);
    check(`${when}: everything that got an OK is stored, without a gap`, lost.length === 0 && now.whole && now.noGap, lost.length ? few(lost) : `${now.changes} changes`);
  }

  await wait(8_000);
  await nothingLost("only the old one");
  stack.image = after;
  const { code, said } = await stack.program("migrate");
  check("the new version's migrate runs next to the old one", code === 0, code === 0 ? "" : said.slice(-500));
  await wait(5_000);
  check("the old one works with the new tables", writers.every(writer => writer.closes.length === 0) && programs.every(program => program.looked === 0), progress());
  const words = (await api("one", owner, "GET", `/v1/docs/${doc}/markdown`, undefined, 200)).markdown.split(/\s+/).length;
  check("and answers", words > 20, `${words} words`);
  await nothingLost("the old one with the new tables");

  const fresh = balancer.add(await stack.copy(), "two");
  for (const writer of writers) if (writer.url === at("two")) writer.live.provider.ws?.close();
  await wait(TOGETHER);
  console.log(`   after ${TOGETHER / 1000} s side by side: ${JSON.stringify(progress())}`);
  await nothingLost("old and new side by side");
  const { code: ended, after: ms } = await stack.end(old, "SIGTERM");
  const gone = Date.now();
  check("the old one ends by itself", ended === 0, `code ${ended} after ${ms} ms`);
  const typed = new Map(writers.map(writer => [writer, writer.typed.size]));
  const back = await until("everything to be saved", () => writers.every(writer => !writer.closedAt && writer.saved.words.length + writer.saved.deleted.length >= typed.get(writer)), 30_000).then(() => true, () => false);
  check("everyone is on the new one soon, and all their words are saved", back, `${(Date.now() - gone) / 1000} s`);
  await nothingLost("only the new one");
  await wait(5_000);
  stopWriting();
  await Promise.race([Promise.all(work), broken]);
  await until("everything to be saved", () => writers.every(writer => !writer.live.hasPendingChanges()), 30_000);
  const reader = await new Reader("fresh", owner, 50, at("two")).open(doc);
  let final = await stored(doc);
  await until("everyone to have the last change", () => [...writers, reader].every(person => everything(person.ydoc) === everything(final.ydoc)), 15_000).catch(() => {});
  final = await stored(doc);
  check("the list of changes has no gap and no double", final.inOrder && final.whole, `${final.changes} changes`);
  const different = [...writers, reader].filter(person => everything(person.ydoc) !== everything(final.ydoc)).map(person => person.name);
  check("every client has what the database has", different.length === 0, different);
  const { wrong, words: count } = wrongWords(final.ydoc, { writers, programs, start: ["start0", "one", "start1", "two", "start2", "three"] });
  check("every typed word is there once", wrong.length === 0, wrong.length ? few(wrong) : `${count} words`);
  const found = await until("search", async () => (await api("two", owner, "GET", `/v1/search?q=${writers[0].saved.words.at(-1)}`, undefined, 200)).results.some(result => result.doc.id === doc), 20_000, 250).then(() => true, () => false);
  check("search knows the last words", found);
  for (const person of [...writers, reader]) person.live.destroy();
  return fresh;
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
await stack.stop();
console.log(`${all - bad} of ${all} checks passed, seed ${seed}`);
process.exit(failed || bad || all !== CHECKS ? 1 : 0);
