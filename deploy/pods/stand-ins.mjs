// Stand-ins for the services Write asks, for the tests in this folder: Accounts, Ting, Contacts, Organizations,
// Postmark and Deepgram, all on one port. Nothing here is real and nothing is kept. Needs only Node.
//
// The test itself uses the addresses that start with /_ :
//   POST /_account {id, kind?, email?, org?}   makes an account and gives its uuid and an access token; with `org`
//                                              it administers that organization
//   GET  /_seen                          everything that was sent, counted
//   POST /_forget {uuid}                Ting no longer knows this account
//   POST /_slow {ting?, email?}          how long Ting and Postmark take to answer, in milliseconds
// Ting's live connection (/v1/ws) can do only what an open page of Write needs: it gets the tings for its session.
import { createServer } from "node:http";
import { createHash, generateKeyPairSync, randomBytes, randomUUID, sign } from "node:crypto";

const port = Number(process.env.PORT ?? 8080);
const ISSUER = process.env.ISSUER ?? "http://stand-ins:8080";
const { publicKey, privateKey } = generateKeyPairSync("ed25519");
const accounts = new Map(); // uuid -> { uuid, id, kind, display_name, email }
const proofs = new Map(); // token -> { app, uuid, scopes }
const subscriptions = new Map(); // uuid -> how often it was registered
const types = new Map();
const contacts = new Map(); // "owner contact" -> contact
const tings = []; // each request that arrived, repeats too
const emails = [];
const sessions = new Map(); // Ting's live connections: session -> what sends to it
const slow = { ting: 0, email: 0 };

const part = value => Buffer.from(JSON.stringify(value)).toString("base64url");
const now = () => Math.floor(Date.now() / 1000);
const pause = ms => new Promise(done => setTimeout(done, ms));

function accessToken(account) {
  const claims = {
    iss: ISSUER, sub: account.uuid, aud: "write", iat: now(), nbf: now() - 5, exp: now() + 3600,
    jti: randomUUID(), fid: randomUUID(), mid: `write:${account.uuid}`, kind: account.kind, id: account.id,
  };
  const input = `${part({ alg: "EdDSA", kid: "test", typ: "JWT" })}.${part(claims)}`;
  return `${input}.${sign(null, Buffer.from(input), privateKey).toString("base64url")}`;
}

/** Whose access token this is. Its signature is Write's to check. */
function claimsOf(token) {
  try {
    const claims = JSON.parse(Buffer.from(token.split(".")[1], "base64url").toString());
    return accounts.has(claims.sub) && claims.exp > now() ? claims : null;
  } catch {
    return null;
  }
}

function newProof(res, about) {
  const token = `sap_${randomBytes(18).toString("base64url")}`;
  proofs.set(token, about);
  reply(res, 201, {
    proof_id: randomUUID(), kind: about.uuid ? "user_verification" : "app_verification", proof_token: token,
    expires_at: new Date(Date.now() + 1_800_000).toISOString(), issuing_app: "write", receiving_app: about.app, user: null, scopes: about.scopes,
  });
}

function reply(res, status, body) {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
}
const refuse = (res, status, code) => reply(res, status, { error: { code, message: code } });
const summary = a => ({ uuid: a.uuid, kind: a.kind, id: a.id, display_name: a.display_name, pfp_url: "", status: "active" });

const server = createServer(async (req, res) => {
  const url = new URL(req.url, "http://stand-ins");
  const path = url.pathname;
  let raw = "";
  for await (const chunk of req) raw += chunk;
  const json = () => JSON.parse(raw || "{}");
  const bearer = (req.headers.authorization ?? "").replace(/^(Bearer|Proof) /i, "");
  const on = (method, pattern) => req.method === method && (typeof pattern === "string" ? path === pattern && [path] : path.match(pattern));
  let found;

  // --- for the test
  if (on("GET", "/healthz")) return reply(res, 200, { ok: true });
  if (on("POST", "/_account")) {
    const { id, kind = "carbon", email = null, org = null } = json();
    const account = { uuid: randomUUID(), id, kind, display_name: id.split(":")[1], email, org };
    accounts.set(account.uuid, account);
    return reply(res, 201, { uuid: account.uuid, id, token: accessToken(account) });
  }
  if (on("POST", "/_slow")) return Object.assign(slow, json()), reply(res, 200, slow);
  if (on("POST", "/_forget")) return reply(res, 200, { forgotten: subscriptions.delete(json().uuid) });
  if (on("GET", "/_seen")) return reply(res, 200, { tings, emails, subscriptions: Object.fromEntries(subscriptions) });

  // --- Accounts
  if (on("GET", "/.well-known/openid-configuration")) {
    return reply(res, 200, { issuer: ISSUER, jwks_uri: `${ISSUER}/.well-known/jwks.json`, authorization_endpoint: `${ISSUER}/authorize`, token_endpoint: `${ISSUER}/v1/oauth/token` });
  }
  if (on("GET", "/.well-known/jwks.json")) {
    return reply(res, 200, { keys: [{ ...publicKey.export({ format: "jwk" }), alg: "EdDSA", use: "sig", kid: "test" }] });
  }
  if (on("POST", "/v1/oauth/introspect")) {
    const token = req.headers["content-type"]?.includes("json") ? json().token : new URLSearchParams(raw).get("token");
    const claims = claimsOf(token ?? "");
    return reply(res, 200, claims ? { active: true, sub: claims.sub, aud: "write", exp: claims.exp, token_type: "access_token", client_id: "write" } : { active: false });
  }
  if (on("GET", "/v1/userinfo")) {
    const account = accounts.get(claimsOf(bearer)?.sub);
    if (!account) return refuse(res, 401, "invalid_token");
    return reply(res, 200, { ...summary(account), sub: account.uuid, email: account.email, verified_emails: account.email ? [account.email] : [] });
  }
  if ((found = on("GET", /^\/v1\/accounts\/by-id\/(.+)$/))) {
    const account = [...accounts.values()].find(a => a.id === decodeURIComponent(found[1]));
    return account ? reply(res, 200, summary(account)) : refuse(res, 404, "not_found");
  }
  if ((found = on("GET", /^\/v1\/accounts\/([^/]+)$/) || on("GET", /^\/v1\/apps\/write\/users\/([^/]+)$/))) {
    const account = accounts.get(found[1]);
    return account ? reply(res, 200, summary(account)) : refuse(res, 404, "not_found");
  }
  if (on("POST", "/v1/proofs/user-verification")) {
    const { subject_token, receiving_app, scopes } = json();
    const claims = claimsOf(subject_token ?? "");
    return claims ? newProof(res, { app: receiving_app, uuid: claims.sub, scopes }) : refuse(res, 401, "invalid_token");
  }
  if (on("POST", "/v1/proofs/app-verification")) {
    const { receiving_app, scopes } = json();
    return newProof(res, { app: receiving_app, uuid: null, scopes });
  }

  // --- Ting
  const proof = proofs.get(bearer);
  if ((found = on("GET", /^\/v1\/apps\/[^/]+\/types$/))) return reply(res, 200, { items: [...types.values()] });
  if (on("POST", /^\/v1\/apps\/[^/]+\/types$/)) return types.set(json().type, json()), reply(res, 201, json());
  if (on("POST", "/v1/subscriptions")) {
    if (!proof?.uuid) return refuse(res, 401, "invalid_proof");
    subscriptions.set(proof.uuid, (subscriptions.get(proof.uuid) ?? 0) + 1);
    return reply(res, 201, { id: `sub_${proof.uuid}`, app_id: "write", for: proof.uuid });
  }
  if (on("POST", "/v1/tings")) {
    if (!proof?.scopes?.includes("tings.send")) return refuse(res, 401, "invalid_proof");
    const ting = json();
    if (ting.session_id) {
      const send = sessions.get(ting.session_id);
      if (!send) return refuse(res, 404, "no_session");
      send({ op: "tings", session_id: ting.session_id, tings: [ting] });
      return reply(res, 202, { id: "ting_live", status: "accepted" });
    }
    // The real Ting's own answer, word for word: Write waits for the person only when it sees this one.
    if (!subscriptions.has(ting.for)) return refuse(res, 403, "recipient_not_registered");
    tings.push({ key: ting.key, type: ting.type, for: ting.for, about: ting.data?.id, role: ting.data?.role });
    await pause(slow.ting);
    return reply(res, 202, { id: `ting_${tings.length}`, status: "accepted" });
  }

  // --- Organizations and Contacts
  if (on("GET", /^\/v1\/integrations\/write\/me$/)) {
    const account = accounts.get(claimsOf(bearer)?.sub);
    const organizations = account?.org ? [{ org_id: account.org, name: "An organization", capabilities: { admin: true, owner: true } }] : [];
    return account ? reply(res, 200, { account_uuid: account.uuid, organizations, groups: [], share_targets: [] }) : refuse(res, 401, "invalid_token");
  }
  if (path.startsWith("/v1/contacts") || path.startsWith("/v1/photos/")) {
    if (!proof?.uuid || proof.app !== "silicon-contacts") return refuse(res, 401, "invalid_proof");
    if (path.startsWith("/v1/photos/")) return res.writeHead(200, { "content-type": "image/png" }), res.end("a photo");
    const mine = [...contacts.values()].filter(c => c.owner === proof.uuid);
    if (req.method === "GET" && path === "/v1/contacts") return reply(res, 200, { items: mine.slice(Number(url.searchParams.get("offset") ?? 0)), total: mine.length });
    if (req.method === "POST") {
      const { id, name, trust } = json();
      const contact = { uuid: id, account: summary(accounts.get(id)), name, trust, photo_id: null, owner: proof.uuid };
      contacts.set(`${proof.uuid} ${id}`, contact);
      return reply(res, 201, contact);
    }
    const contact = contacts.get(`${proof.uuid} ${path.split("/").pop()}`);
    return contact ? reply(res, 200, contact) : refuse(res, 404, "not_found");
  }

  // --- Postmark
  if (on("POST", "/email")) {
    const { To, Subject } = json();
    emails.push({ to: To, subject: Subject });
    await pause(slow.email);
    return reply(res, 200, { ErrorCode: 0, Message: "OK" });
  }
  // --- Deepgram
  if (on("POST", "/listen")) return reply(res, 200, { results: { channels: [{ alternatives: [{ transcript: "What was said." }] }] } });
  refuse(res, 404, "not_found");
});
/** A WebSocket for short messages: text is JSON, a ping gets its pong. */
server.on("upgrade", (req, socket) => {
  if (!req.url.startsWith("/v1/ws")) return socket.destroy();
  const accept = createHash("sha1").update(`${req.headers["sec-websocket-key"]}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest("base64");
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: ${accept}\r\n\r\n`);
  const frame = (kind, bytes) => socket.write(Buffer.concat([
    bytes.length < 126 ? Buffer.from([0x80 | kind, bytes.length]) : Buffer.from([0x80 | kind, 126, bytes.length >> 8, bytes.length & 255]), bytes,
  ]));
  const send = value => frame(1, Buffer.from(JSON.stringify(value)));
  const session = `recv_${randomUUID()}`;
  sessions.set(session, send);
  let left = Buffer.alloc(0);
  socket.on("data", bytes => {
    left = Buffer.concat([left, bytes]);
    while (left.length >= 6) {
      const long = (left[1] & 127) === 126;
      const length = long ? left.readUInt16BE(2) : left[1] & 127;
      const start = long ? 8 : 6;
      if (left.length < start + length) return;
      const kind = left[0] & 15;
      const mask = left.subarray(start - 4, start);
      const said = Buffer.from(left.subarray(start, start + length).map((byte, at) => byte ^ mask[at % 4]));
      left = left.subarray(start + length);
      if (kind === 8) return socket.end();
      if (kind === 9) frame(10, said);
      if (kind !== 1) continue;
      const { op, request_id } = JSON.parse(said);
      send({ op: op === "register" ? "registered" : "error", request_id });
    }
  });
  socket.on("error", () => {});
  socket.on("close", () => sessions.delete(session));
  send({ op: "ready", protocol: "v1", session_id: session });
});
server.listen(port, () => console.log(`the stand-ins answer on ${port}`));
process.on("SIGTERM", () => process.exit(0));
