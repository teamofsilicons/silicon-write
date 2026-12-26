// The website's own live connection (web/lib/write/live.ts), one per person, without a browser. Only the calls to the
// website's server are replaced: they go straight to Write with the person's token.
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import net from "node:net";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { request } from "./live-stack.mjs";

const web = fileURLToPath(new URL("../../web/", import.meta.url));
const people = (globalThis.writeTestPeople = []);
let at, ts;

/** Browsers say "close" after a failed try to connect, and only then y-websocket tries again. An older Node says "error" alone. */
async function needsANewerNode() {
  const server = net.createServer(socket => socket.destroy());
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const socket = new WebSocket(`ws://127.0.0.1:${server.address().port}`);
  const closed = await new Promise(done => {
    socket.addEventListener("close", () => done(true));
    socket.addEventListener("error", () => setTimeout(done, 1000, false));
  });
  server.close();
  if (!closed) throw new Error(`Node ${process.version} is too old for this test: its WebSocket doesn't say "close" when it can't connect, as browsers do. deploy/pods/test.sh runs it in a container with a newer Node.`);
}

/** Installs the exact versions the website uses into `folder` and returns its Yjs. */
export async function prepare(folder) {
  await needsANewerNode();
  const wanted = JSON.parse(readFileSync(join(web, "package.json"), "utf8"));
  const packages = ["yjs", "y-websocket", "y-protocols", "lib0", "typescript"]
    .map(name => `${name}@${wanted.dependencies[name] ?? wanted.devDependencies[name]}`);
  at = join(folder, "website");
  mkdirSync(at);
  writeFileSync(join(at, "package.json"), '{"private":true}');
  execFileSync("npm", ["install", "--silent", "--ignore-scripts", "--no-audit", "--no-fund", "--save-exact", ...packages], { cwd: at, stdio: "inherit" });
  ts = createRequire(join(at, "package.json"))("typescript");
  process.setMaxListeners(0); // each connection of y-websocket wants to know when the program ends
  writeFileSync(join(at, "yjs.mjs"), 'export * from "yjs";');
  return import(pathToFileURL(join(at, "yjs.mjs")).href);
}

/** Puts one of the website's files, and those it needs from beside it, as JavaScript into `folder`. */
function put(name, folder) {
  const options = { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022, verbatimModuleSyntax: true };
  const { outputText } = ts.transpileModule(readFileSync(join(web, "lib/write", `${name}.ts`), "utf8"), { compilerOptions: options });
  writeFileSync(join(folder, `${name}.mjs`), outputText.replace(/ from "(@\/lib\/client\/api|\.\/[^"]+)"/g, (_, from) => {
    if (from.startsWith("@")) return ' from "./api.mjs"';
    put(from.slice(2), folder);
    return ` from "${from}.mjs"`;
  }));
}

/** Opens a doc as this person, as the website's editor does. All of it goes to `url`, whatever address Write names. */
export async function open(url, person, doc) {
  const number = people.push({
    async post(path) {
      const { status, body } = await request(url, "POST", path, { token: person.token });
      if (status !== 200) throw Object.assign(new Error(body?.error?.message ?? `${status}`), { status, code: body?.error?.code });
      return { ...body, url: body.url.replace(/^ws:\/\/[^/]+/, url.replace(/^http/, "ws")) };
    },
  }) - 1;
  const folder = join(at, `person-${number}`);
  mkdirSync(folder);
  writeFileSync(join(folder, "api.mjs"), `export const api = globalThis.writeTestPeople[${number}]; export const seg = encodeURIComponent;`);
  put("live", folder);
  const { connectLive } = await import(pathToFileURL(join(folder, "live.mjs")).href);
  return connectLive(doc);
}
