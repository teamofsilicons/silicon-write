// Addresses the service gives out for one call without an access token: sending a file from a browser, and drawing a
// doc's PDF on the site. Each works only for what it was given for, and only while its owner has access.

import { before, test } from "node:test";
import assert from "node:assert/strict";

import { signUpCarbon, carbonTokens, writeApi, unique, env } from "../lib/stack.mjs";

const elsewhere = { origin: "https://frontend.example" };
const member = async label => {
  const carbon = await signUpCarbon(label);
  return { ...carbon, api: writeApi((await carbonTokens(carbon)).access_token) };
};
const file = (name, bytes, fields = {}) => {
  const form = new FormData();
  for (const [key, value] of Object.entries(fields)) form.append(key, value);
  form.append("file", new Blob([bytes]), name);
  return form;
};
/** The service refuses an address before it reads the file, and hangs up. Node may still be sending then, and doesn't look at the answer. */
const hungUp = error => ["EPIPE", "ECONNRESET", "UND_ERR_SOCKET"].includes(error.cause?.code);
/** As a browser on another site: no token, no cookies. */
const send = async (url, form, tries = 5) => {
  let response;
  try {
    response = await fetch(url, { method: "POST", body: form, headers: elsewhere });
  } catch (error) {
    if (tries > 1 && hungUp(error)) return send(url, form, tries - 1);
    throw error;
  }
  return { status: response.status, headers: response.headers, body: await response.json() };
};

let owner;
let friend;
before(async () => { [owner, friend] = [await member("tickets"), await member("ticketsfriend")]; });

async function newDoc(text) {
  const created = await owner.api.post("/v1/docs", { title: `Tickets ${unique()}`, markdown: `${text}\n` });
  assert.equal(created.status, 201, JSON.stringify(created.body));
  return created.body.id;
}
async function addressFor(who, path) {
  const answer = await who.api.post("/v1/uploads", { path });
  assert.equal(answer.status, 200, JSON.stringify(answer.body));
  assert.ok(answer.body.url.startsWith(`${env.api}${path}?ticket=`), answer.body.url);
  return answer.body.url;
}

test("a file goes straight to the service once, as the person who asked", { timeout: 120_000 }, async () => {
  const url = await addressFor(owner, "/v1/docs/import");
  const imported = await send(url, file("plan.md", "# Plan\n\nSent directly.\n", { title: "Direct" }));
  assert.equal(imported.status, 201, JSON.stringify(imported.body));
  assert.equal(imported.headers.get("access-control-allow-origin"), "*");
  assert.equal(imported.headers.get("access-control-allow-credentials"), null);
  const saved = await owner.api.get(`/v1/docs/${imported.body.id}/markdown`);
  assert.match(saved.body.markdown, /Sent directly\./, "it is the owner's doc");
  assert.equal((await send(url, file("again.md", "Again"))).status, 401, "the address works once");

  // Larger than a site on Vercel can pass on.
  const png = Buffer.concat([Buffer.from("89504e470d0a1a0a0000000d49484452", "hex"), Buffer.alloc(6 * 1024 * 1024)]);
  const image = await send(await addressFor(owner, `/v1/docs/${imported.body.id}/assets`), file("large.png", png));
  assert.equal(image.status, 201, JSON.stringify(image.body));
  assert.ok(image.body.url.startsWith(`${env.web}/assets/a_`));

  const version = await send(await addressFor(owner, `/v1/docs/${imported.body.id}/import`), file("next.md", "Second version.\n"));
  assert.equal(version.status, 200, JSON.stringify(version.body));
});

test("an upload address is only for its own path, and gives nobody more access", { timeout: 120_000 }, async () => {
  const id = await newDoc("Private.");
  const url = await addressFor(owner, "/v1/docs/import");
  const ticket = new URL(url).searchParams.get("ticket");
  assert.equal((await send(`${env.api}/v1/docs/${id}/import?ticket=${ticket}`, file("x.md", "x"))).status, 403);
  assert.equal((await send(`${env.api}/v1/docs/import?ticket=${ticket}x`, file("x.md", "x"))).status, 401);
  assert.equal((await fetch(`${env.api}/v1/docs/${id}/beautiful-pdf/source?ticket=${ticket}`)).status, 403);
  assert.equal((await fetch(`${env.api}/v1/docs?ticket=${ticket}`)).status, 401, "it is no sign-in");
  // Someone without access gets no further with an address than with their own sign-in.
  assert.equal((await send(await addressFor(friend, `/v1/docs/${id}/import`), file("x.md", "x"))).status, 404);
  for (const path of ["/v1/docs", `/v1/docs/${id}`, `/v1/docs/${id}/markdown`, "/v1/docs/d_1/../import", "https://example.com/v1/docs/import", ""]) {
    assert.equal((await owner.api.post("/v1/uploads", { path })).status, 422, path);
  }
  assert.equal((await writeApi().post("/v1/uploads", { path: "/v1/docs/import" })).status, 401);
});

test("the PDF is drawn from a ticket for one doc, which ends with the person's access", { timeout: 120_000 }, async () => {
  const [id, other] = [await newDoc("Drawn on the site."), await newDoc("Another doc.")];
  const shared = await owner.api.post(`/v1/docs/${id}/sharing`, { to: friend.id, role: "viewer" });
  assert.equal(shared.status, 201, JSON.stringify(shared.body));

  const answer = await friend.api.raw("GET", `/v1/docs/${id}/beautiful-pdf?theme=dark`, undefined, { redirect: "manual" });
  assert.equal(answer.status, 307);
  const location = new URL(answer.headers.get("location"));
  assert.equal(`${location.origin}${location.pathname}`, `${env.web}/api/v1/docs/${id}/beautiful-pdf`);
  assert.equal(location.searchParams.get("theme"), "dark");
  assert.equal(location.searchParams.get("token"), null);
  const ticket = location.searchParams.get("ticket");
  const source = doc => fetch(`${env.api}/v1/docs/${doc}/beautiful-pdf/source?ticket=${ticket}`);

  const read = await source(id);
  assert.equal(read.status, 200);
  assert.match(await read.text(), /Drawn on the site\./);
  assert.equal((await source(other)).status, 403, "only that doc");
  assert.equal((await send(`${env.api}/v1/docs/${id}/import?ticket=${ticket}`, file("x.md", "x"))).status, 403, "it is no upload address");
  const live = (await friend.api.post(`/v1/docs/${id}/live`)).body.ticket;
  assert.equal((await fetch(`${env.api}/v1/docs/${id}/beautiful-pdf/source?ticket=${live}`)).status, 403, "a live ticket reads no PDF");

  const entry = (await owner.api.get(`/v1/docs/${id}/sharing`)).body.members.find(m => m.account?.uuid === friend.uuid);
  const removed = await owner.api.del(`/v1/docs/${id}/sharing/${encodeURIComponent(entry.id ?? entry.member ?? friend.uuid)}`);
  assert.ok(removed.status < 300, JSON.stringify(removed.body));
  assert.equal((await source(id)).status, 404, "access that ended ends the ticket");
  assert.equal((await friend.api.raw("GET", `/v1/docs/${id}/beautiful-pdf`, undefined, { redirect: "manual" })).status, 404);
  assert.equal((await owner.api.raw("GET", `/v1/docs/${id}/beautiful-pdf?theme=blue`, undefined, { redirect: "manual" })).status, 422);
});
