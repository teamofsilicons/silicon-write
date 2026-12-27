// Stands between Write and Postgres in unfinished-edits.mjs, and can wait at one message, as a busy pool or a slow
// network does. Postgres is DATABASE (host:port); Write connects to PORT, and the test asks on ASK:
//   POST /at/BEGIN    wait at the next BEGIN: Postgres doesn't get it yet
//   POST /at/COMMIT   wait at the next COMMIT: Postgres gets it, and its answer waits
//   GET  /there       answers when that message is there
//   POST /on          goes on
// Or it breaks a connection at the next COMMIT:
//   POST /lose/commit   before Postgres gets it
//   POST /lose/answer   after Postgres did it, before Write hears of it
//   POST /lose/both     the COMMIT goes nowhere and nobody hears of it, as when Write freezes. The connection stays
import http from "node:http";
import net from "node:net";

const [host, port] = process.env.DATABASE.split(":");
let at = null;
/** What gets lost at the next COMMIT: "commit", "answer" or "both". */
let lose = null;
let goOn = () => {};
let arrived, there;

net.createServer(app => {
  const db = net.connect(Number(port), host);
  // What waits, in its order: a connection never changes the order of messages.
  let toDatabase = null;
  let toWrite = null;
  let breaks = false;
  for (const [from, other] of [[app, db], [db, app]]) {
    from.on("error", () => other.destroy());
    from.on("close", () => other.destroy());
  }
  app.on("data", part => {
    if (toDatabase) return toDatabase.push(part);
    if (lose && part.includes("COMMIT\0")) {
      if (lose === "both") toDatabase = [];
      else if (lose === "commit") app.destroy();
      else breaks = db.write(part) || true;
      lose = null;
      return;
    }
    if (!at || !part.includes(`${at}\0`)) return db.write(part);
    if (at === "BEGIN") {
      toDatabase = [part];
      goOn = () => { const parts = toDatabase; toDatabase = null; for (const one of parts) db.write(one); };
    } else {
      toWrite = [];
      goOn = () => { const parts = toWrite; toWrite = null; for (const one of parts) app.write(one); };
      db.write(part);
    }
    at = null;
    arrived();
  });
  db.on("data", part => (breaks ? app.destroy() : toWrite ? toWrite.push(part) : app.write(part)));
}).listen(Number(process.env.PORT));

http.createServer(async (request, response) => {
  if (request.url.startsWith("/at/")) {
    there = new Promise(done => { arrived = done; });
    at = request.url.slice(4);
  } else if (request.url.startsWith("/lose/")) {
    lose = request.url.slice(6);
  } else if (request.url === "/there") {
    await there;
  } else if (request.url === "/on") {
    goOn();
  }
  response.end();
}).listen(Number(process.env.ASK));
process.on("SIGTERM", () => process.exit(0));
