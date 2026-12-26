// The surroundings of the live tests: Postgres 18, the stand-ins for the other services, and copies of Write that can be
// stopped, killed and replaced behind the same address. Everything is called silicon-write-live-… and is removed at the
// end, also after a failure.
//
// A copy is a container of an image, or, with WRITE_API_BINARY, a process of a program that was just built.
import { execFile, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtempSync, openSync, readFileSync, rmSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

export const sleep = ms => new Promise(done => setTimeout(done, ms));
const here = fileURLToPath(new URL(".", import.meta.url));
const name = `silicon-write-live-${randomBytes(4).toString("hex")}`;
const run = promisify(execFile);
const docker = async (...args) => (await run("docker", args, { maxBuffer: 1 << 28 })).stdout.trim();

export async function until(what, check, timeout = 20_000, pause = 25) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeout) {
    try {
      last = await check();
      if (last) return last;
    } catch (error) {
      last = error.message;
    }
    await sleep(pause);
  }
  throw new Error(`waited ${timeout} ms for ${what} (last: ${typeof last === "string" ? last : JSON.stringify(last)})`);
}

const freePort = () => new Promise((done, fail) => {
  const server = net.createServer().on("error", fail).listen(0, "127.0.0.1", () => {
    const { port } = server.address();
    server.close(() => done(port));
  });
});

/** One request on its own connection. */
export function request(base, method, path, { token, body, headers = {}, timeout = 20_000 } = {}) {
  return new Promise((done, fail) => {
    const payload = body === undefined || Buffer.isBuffer(body) ? body : JSON.stringify(body);
    const sent = http.request(base + path, {
      method, agent: false, timeout,
      headers: {
        ...(token ? { authorization: `Bearer ${token}` } : {}),
        ...(payload === undefined ? {} : { "content-type": "application/json", "content-length": Buffer.byteLength(payload) }),
        ...headers,
      },
    }, response => {
      const parts = [];
      response.on("data", part => parts.push(part));
      response.on("error", fail);
      response.on("aborted", () => fail(new Error("the answer broke off")));
      response.on("end", () => {
        const text = Buffer.concat(parts).toString();
        let value = text;
        try { value = JSON.parse(text); } catch { /* not JSON */ }
        done({ status: response.statusCode, body: value, headers: response.headers });
      });
    });
    sent.on("timeout", () => sent.destroy(new Error("no answer in time")));
    sent.on("error", fail);
    sent.end(payload);
  });
}

/** Containers of one run can start this many copies: each has its own port in the network they share. */
const PORTS = Array.from({ length: 12 }, (_, at) => 8081 + at);

/** The one address people know. It passes each connection to the copy that runs; while there is none, it hangs up. */
class Address {
  copy = null;
  sockets = new Set();

  async start() {
    this.server = net.createServer(socket => this.pass(socket));
    await new Promise(done => this.server.listen(0, "127.0.0.1", done));
    this.url = `http://127.0.0.1:${this.server.address().port}`;
  }

  pass(socket) {
    socket.on("error", () => {});
    if (!this.copy) return socket.destroy();
    const there = net.connect(Number(new URL(this.copy.url).port), "127.0.0.1");
    for (const [from, to] of [[socket, there], [there, socket]]) {
      this.sockets.add(from);
      from.on("error", () => to.destroy());
      from.on("close", () => { this.sockets.delete(from); to.destroy(); });
      from.pipe(to);
    }
  }

  stop() {
    this.server.close();
    for (const socket of this.sockets) socket.destroy();
  }
}

/**
 * Stands in front of several copies, with one address for each side: "one" and "two" lead to the copy of that side while it
 * looks healthy, and to another one otherwise. Like a real load balancer it asks only now and then, needs a few bad
 * answers in a row to believe that a copy is gone, and sends people there until then.
 */
export class Balancer {
  copies = [];
  sockets = new Set();
  servers = [];
  ports = {};

  async start() {
    for (const side of ["one", "two"]) {
      const server = net.createServer(socket => this.pass(socket, side));
      await new Promise(done => server.listen(0, "127.0.0.1", done));
      this.servers.push(server);
      this.ports[side] = server.address().port;
    }
    this.timer = setInterval(() => this.ask(), 1000);
  }

  add(copy, side) {
    this.copies.push(Object.assign(copy, { side, wrong: 0 }));
    return copy;
  }

  ask() {
    for (const copy of this.copies) {
      request(copy.url, "GET", "/readyz", { timeout: 900 })
        .then(({ status }) => { copy.wrong = status === 200 ? 0 : copy.wrong + 1; }, () => { copy.wrong++; });
    }
  }

  pass(socket, side) {
    const healthy = this.copies.filter(copy => copy.wrong < 3);
    // When all of them look bad, any is as good as another.
    const copy = healthy.find(copy => copy.side === side) ?? healthy[0] ?? this.copies.findLast(copy => !copy.gone);
    socket.on("error", () => {});
    if (!copy) return socket.destroy();
    const there = net.connect(Number(new URL(copy.url).port), "127.0.0.1");
    for (const [from, to] of [[socket, there], [there, socket]]) {
      this.sockets.add(from);
      from.on("error", () => to.destroy());
      from.on("close", () => { this.sockets.delete(from); to.destroy(); });
      from.pipe(to);
    }
  }

  url(side) {
    return `http://127.0.0.1:${this.ports[side]}`;
  }

  stop() {
    clearInterval(this.timer);
    for (const server of this.servers) server.close();
    for (const socket of this.sockets) socket.destroy();
  }
}

export class Stack {
  copies = [];
  container = `${name}-pg`;
  address = new Address();
  tidy = [];

  constructor({ image, binary }) {
    this.image = image;
    this.binary = binary;
    this.folder = mkdtempSync(join(tmpdir(), "silicon-write-live-"));
    this.tidy.push(() => rmSync(this.folder, { recursive: true, force: true }));
    this.password = randomBytes(18).toString("hex");
    this.secret = randomBytes(32).toString("hex");
  }

  async start() {
    await docker("network", "create", name);
    this.tidy.push(() => docker("network", "rm", name));
    this.tidy.push(() => docker("volume", "rm", "-f", `${name}-pg`));
    this.tidy.push(() => docker("rm", "-f", "-v", `${name}-pg`));
    await docker("run", "-d", "--name", `${name}-pg`, "--network", name, "-p", "127.0.0.1::5432", "-v", `${name}-pg:/var/lib/postgresql`,
      "-e", `POSTGRES_PASSWORD=${this.password}`, "postgres:18-alpine", "-c", "max_connections=60");
    // The first start is only for setting it up, and answers on the socket alone.
    await until("Postgres", () => docker("exec", `${name}-pg`, "pg_isready", "-h", "127.0.0.1").then(() => true), 90_000, 300);
    this.version = await this.sql("show server_version", "postgres");
    await this.sql(`create role write login password '${this.password}'`, "postgres");
    await this.sql("create database write owner write", "postgres");
    if (this.binary) {
      const port = await freePort();
      this.services = this.asked = `http://127.0.0.1:${port}`;
      const child = spawn(process.execPath, [join(here, "stand-ins.mjs")], { env: { PATH: process.env.PATH, PORT: port, ISSUER: this.services }, stdio: ["ignore", "ignore", "inherit"] });
      this.tidy.push(() => { child.kill("SIGKILL"); });
      this.postgres = (await docker("port", `${name}-pg`, "5432")).split("\n")[0];
    } else {
      const container = `${name}-stand-ins`;
      this.tidy.push(() => docker("rm", "-f", container));
      // The copies share this container's network: Ting's client wants HTTPS, or an address on its own computer.
      this.network = container;
      this.services = "http://127.0.0.1:8080";
      await docker("create", "--name", container, "--network", name, ...[8080, ...PORTS].flatMap(port => ["-p", `127.0.0.1::${port}`]), "-e", `ISSUER=${this.services}`, "node:22-alpine", "node", "/stand-ins.mjs");
      await docker("cp", join(here, "stand-ins.mjs"), `${container}:/stand-ins.mjs`);
      await docker("start", container);
      this.asked = `http://${(await docker("port", container, "8080")).split("\n")[0]}`;
      this.postgres = `${name}-pg:5432`;
    }
    await until("the stand-ins", async () => (await request(this.asked, "GET", "/healthz")).status === 200);
    await this.address.start();
    this.tidy.push(() => this.address.stop());
    const { code, said } = await this.program("migrate");
    if (code !== 0) throw new Error(`migrate ended with ${code}: ${said.slice(-2000)}`);
  }

  env(bind) {
    return {
      WRITE_DATABASE_URL: `postgres://write:${this.password}@${this.postgres}/write`,
      WRITE_APP_SECRET: "made-up-for-this-test",
      WRITE_TICKET_SECRET: this.secret,
      WRITE_ENVIRONMENT: "development",
      WRITE_BIND: bind,
      SILICON_WRITE_BACKEND_URL: this.address.url,
      SILICON_WRITE_URL: "http://pages.example.test",
      // Every other service too: nothing here may ask a real one.
      SILICON_ACCOUNTS_BACKEND_URL: this.services,
      SILICON_CONTACTS_BACKEND_URL: this.services,
      SILICON_ORGANIZATIONS_BACKEND_URL: this.services,
      SILICON_TING_BACKEND_URL: this.services,
      WRITE_KEEP_SERVING_SECONDS: "5",
      WRITE_LOG: process.env.WRITE_LOG ?? "info,sqlx=warn,tower_http=warn",
    };
  }

  /** Runs one of the program's commands, with nothing but the database, and gives what it said. */
  async program(...args) {
    const url = this.env("").WRITE_DATABASE_URL;
    const command = this.binary
      ? [this.binary, args, { env: { PATH: process.env.PATH, WRITE_DATABASE_URL: url }, cwd: this.folder }]
      : ["docker", ["run", "--rm", "--name", `${name}-program`, "--network", name, "-e", `WRITE_DATABASE_URL=${url}`, this.image, ...args]];
    return run(...command).then(({ stdout, stderr }) => ({ code: 0, out: stdout, said: stdout + stderr }),
      error => ({ code: error.code, out: error.stdout ?? "", said: `${error.stdout ?? ""}${error.stderr ?? error.message}` }));
  }

  /** Puts between.mjs between the copies that start from now on and Postgres. The test asks it at `this.between`. */
  async standBetween() {
    const file = join(here, "between.mjs");
    if (this.binary) {
      const [port, ask] = [await freePort(), await freePort()];
      const child = spawn(process.execPath, [file], { env: { PATH: process.env.PATH, DATABASE: this.postgres, PORT: port, ASK: ask }, stdio: ["ignore", "ignore", "inherit"] });
      this.tidy.push(() => { child.kill("SIGKILL"); });
      this.postgres = `127.0.0.1:${port}`;
      this.between = `http://127.0.0.1:${ask}`;
    } else {
      const container = `${name}-between`;
      this.tidy.push(() => docker("rm", "-f", container));
      await docker("create", "--name", container, "--network", name, "-p", "127.0.0.1::8080", "-e", `DATABASE=${this.postgres}`, "-e", "PORT=5432", "-e", "ASK=8080", "node:22-alpine", "node", "/between.mjs");
      await docker("cp", file, `${container}:/between.mjs`);
      await docker("start", container);
      this.postgres = `${container}:5432`;
      this.between = `http://${(await docker("port", container, "8080")).split("\n")[0]}`;
    }
    await until("between.mjs", async () => (await request(this.between, "GET", "/")).status === 200);
  }

  settings(port) {
    return Object.entries({ ...this.env(`0.0.0.0:${port}`), WRITE_DATA_DIR: "/tmp/data" }).flatMap(([key, value]) => ["-e", `${key}=${value}`]);
  }

  /** Starts a new copy, with nothing kept from the one before, and puts it behind the address. */
  async copy({ image = this.image, binary = this.binary } = {}) {
    const number = this.copies.length + 1;
    const copy = { number };
    if (binary) {
      const port = await freePort();
      const log = join(this.folder, `copy-${number}.log`);
      const folder = mkdtempSync(join(this.folder, "copy-"));
      const child = spawn(binary, [], { env: { PATH: process.env.PATH, ...this.env(`127.0.0.1:${port}`), WRITE_DATA_DIR: folder }, cwd: folder, stdio: ["ignore", openSync(log, "a"), openSync(log, "a")] });
      copy.ended = new Promise(done => child.on("exit", (code, signal) => { copy.gone = true; done(code ?? signal); }));
      copy.url = `http://127.0.0.1:${port}`;
      copy.signal = async signal => { child.kill(signal); };
      copy.log = async () => readFileSync(log, "utf8");
      this.tidy.push(() => { child.kill("SIGKILL"); });
    } else {
      const container = `${name}-copy-${number}`;
      this.tidy.push(() => docker("rm", "-f", "-v", container));
      const port = PORTS[number - 1];
      await docker("run", "-d", "--name", container, "--network", `container:${this.network}`, "--read-only", "--tmpfs", "/tmp:size=16m", "--memory", "1g",
        "--cap-drop", "ALL", "--security-opt", "no-new-privileges", ...this.settings(port), image, "serve");
      copy.url = `http://${(await docker("port", this.network, String(port))).split("\n")[0]}`;
      copy.ended = docker("wait", container).then(code => { copy.gone = true; return Number(code); }, () => null);
      copy.signal = signal => docker("kill", "-s", signal, container);
      copy.log = async () => { const { stdout, stderr } = await run("docker", ["logs", container], { maxBuffer: 1 << 28 }); return stdout + stderr; };
    }
    this.copies.push(copy);
    await until(`copy ${number} to be ready`, async () => {
      if (copy.gone) throw new Error("it ended");
      return (await request(copy.url, "GET", "/readyz", { timeout: 2000 })).status === 200;
    }, 60_000, 200).catch(async error => { throw new Error(`${error.message}\n${(await copy.log()).slice(-3000)}`); });
    this.address.copy = copy;
    return copy;
  }

  /** Sends a signal, waits until the copy is gone, and says how it ended and after how long. */
  async end(copy, signal) {
    const start = Date.now();
    await copy.signal(signal);
    const code = await copy.ended;
    if (this.address.copy === copy) this.address.copy = null;
    return { code, after: Date.now() - start };
  }

  /** Runs SQL as the database's administrator; what comes back is text. */
  async sql(statement, database = "write") {
    const child = run("docker", ["exec", "-i", `${name}-pg`, "psql", "-U", "postgres", "-d", database, "-v", "ON_ERROR_STOP=1", "-qAt"], { maxBuffer: 1 << 29 });
    child.child.stdin.end(statement);
    return (await child).stdout.trim();
  }

  /** A new account, with an access token. */
  async person() {
    return (await request(this.asked, "POST", "/_account", { body: { id: `c:p${randomBytes(8).toString("hex")}` } })).body;
  }

  async stop() {
    for (const step of this.tidy.reverse()) {
      try { await step(); } catch { /* it may be gone already */ }
    }
  }
}
