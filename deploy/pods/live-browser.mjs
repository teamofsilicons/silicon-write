// The website's own live connection (web/lib/write/live.ts), one per person, without a browser. Only the calls to the
// website's server are replaced: they go straight to Write with the person's token.
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import * as nodeModule from "node:module";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { request } from "./live-stack.mjs";

const web = fileURLToPath(new URL("../../web/", import.meta.url));
const people = (globalThis.writeTestPeople = []);

/** Installs the exact versions the website uses into `folder` and returns its Yjs. */
export async function prepare(folder) {
  const wanted = JSON.parse(readFileSync(join(web, "package.json"), "utf8"));
  const packages = ["yjs", "y-websocket", "y-protocols", "lib0", "typescript"]
    .map(name => `${name}@${wanted.dependencies[name] ?? wanted.devDependencies[name]}`);
  const at = join(folder, "website");
  mkdirSync(at);
  writeFileSync(join(at, "package.json"), '{"private":true}');
  execFileSync("npm", ["install", "--silent", "--ignore-scripts", "--no-audit", "--no-fund", "--save-exact", ...packages], { cwd: at, stdio: "inherit" });
  const from = pathToFileURL(join(at, "from.mjs")).href;
  const ts = nodeModule.createRequire(from)("typescript");
  const hooks = {
    resolve(name, context, next) {
      const who = new URL(context.parentURL ?? "file:///").search;
      if (name === "@/lib/client/api") {
        return { url: `data:text/javascript,export const api = globalThis.writeTestPeople[${Number(who.slice(1))}]; export const seg = encodeURIComponent;`, shortCircuit: true };
      }
      if (name.startsWith("./") && context.parentURL?.startsWith(pathToFileURL(web).href)) {
        return { url: `${new URL(name, context.parentURL).href}.ts${who}`, shortCircuit: true };
      }
      if (/^(yjs|y-websocket|y-protocols|lib0)(\/|$)/.test(name) && !context.parentURL?.includes("/node_modules/")) {
        return next(name, { ...context, parentURL: from });
      }
      return next(name, context);
    },
    load(url, context, next) {
      if (!url.startsWith(pathToFileURL(web).href)) return next(url, context);
      const source = readFileSync(fileURLToPath(url), "utf8");
      const options = { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022, verbatimModuleSyntax: true };
      return { format: "module", source: ts.transpileModule(source, { compilerOptions: options }).outputText, shortCircuit: true };
    },
  };
  if (typeof nodeModule.registerHooks === "function") {
    nodeModule.registerHooks(hooks);
  } else {
    // Node 22.11 has register, while registerHooks arrived later in the 22 line.
    const loader = join(at, "loader.mjs");
    const root = pathToFileURL(web).href;
    writeFileSync(loader, `
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
const web = ${JSON.stringify(root)};
const from = ${JSON.stringify(from)};
const ts = createRequire(from)("typescript");
export async function resolve(name, context, next) {
  const who = new URL(context.parentURL ?? "file:///").search;
  if (name === "@/lib/client/api") return { url: "data:text/javascript,export const api = globalThis.writeTestPeople[" + Number(who.slice(1)) + "]; export const seg = encodeURIComponent;", shortCircuit: true };
  if (name.startsWith("./") && context.parentURL?.startsWith(web)) return { url: new URL(name, context.parentURL).href + ".ts" + who, shortCircuit: true };
  if (/^(yjs|y-websocket|y-protocols|lib0)(\\/|$)/.test(name) && !context.parentURL?.includes("/node_modules/")) return next(name, { ...context, parentURL: from });
  return next(name, context);
}
export async function load(url, context, next) {
  if (!url.startsWith(web)) return next(url, context);
  const source = readFileSync(fileURLToPath(url), "utf8");
  const options = { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022, verbatimModuleSyntax: true };
  return { format: "module", source: ts.transpileModule(source, { compilerOptions: options }).outputText, shortCircuit: true };
}
`);
    nodeModule.register(pathToFileURL(loader).href, from);
  }
  process.setMaxListeners(0); // each connection of y-websocket wants to know when the program ends
  return import("yjs");
}

/** Opens a doc as this person, as the website's editor does. */
export async function open(url, person, doc) {
  const number = people.push({
    async post(path) {
      const { status, body } = await request(url, "POST", path, { token: person.token });
      if (status !== 200) throw Object.assign(new Error(body?.error?.message ?? `${status}`), { status, code: body?.error?.code });
      return body;
    },
  }) - 1;
  const { connectLive } = await import(`${pathToFileURL(join(web, "lib/write/live.ts")).href}?${number}`);
  return connectLive(doc);
}
