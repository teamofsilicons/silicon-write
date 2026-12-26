// Calls from other websites.
//
//   node --test e2e/api/cross-site.test.mjs
//
// The backend answers calls from any website on purpose (docs/api.md, "Connect an interface"). That is safe only
// because it uses no cookies: a browser adds cookies to a request by itself, whatever site makes it, but never a
// token. So:
//  - a sign-in cookie alone gets nothing, not even the website's own, real one;
//  - the backend never tells a browser that it may send cookies along (Access-Control-Allow-Credentials), and it
//    never sets one.
//
// The website is different: it does keep the sign-in in a cookie. So its answers must never be open to other sites.
//
// The cookie in these tests is a real one, from signing in on the website, which must run (env.web).

import { before, describe, test } from "node:test";
import assert from "node:assert/strict";

import { carbonTokens, env, signUpCarbon, unique, websiteCookies, writeApi } from "../lib/stack.mjs";

const OTHER_SITE = "https://other-site.example";

/** One call as a browser would make it from a page of `origin`, to the backend or to `base`; `headers` are added. */
async function call(method, path, { base = env.api, origin = OTHER_SITE, headers = {}, body } = {}) {
  const response = await fetch(`${base}${path}`, {
    method,
    headers: { accept: "application/json", origin, ...(body === undefined ? {} : { "content-type": "application/json" }), ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  let parsed = text;
  try {
    parsed = JSON.parse(text);
  } catch {}
  return { status: response.status, headers: response.headers, body: parsed };
}

let owner, bearer, cookie, doc;

before(async () => {
  owner = await signUpCarbon("crosssite");
  const tokens = await carbonTokens(owner);
  bearer = { authorization: `Bearer ${tokens.access_token}` };

  // A real sign-in cookie: with it, the website answers as this Carbon.
  cookie = { cookie: await websiteCookies(owner) };
  const me = await call("GET", "/api/v1/me", { base: env.web, origin: env.web, headers: cookie });
  assert.equal(me.status, 200, "the website takes the cookie");
  assert.equal(me.body.account.id, owner.id);

  const made = await writeApi(tokens.access_token).post("/v1/docs", { title: `Private ${unique()}`, markdown: "Only for its owner." });
  assert.equal(made.status, 201);
  doc = made.body;
});

describe("a sign-in cookie without a token", () => {
  test("is refused with 401, from another website and from Write's own", async () => {
    const title = `Made with a cookie ${unique()}`;
    for (const origin of [OTHER_SITE, env.web]) {
      for (const [method, path, body] of [
        ["GET", "/v1/me"],
        ["GET", "/v1/docs"],
        ["GET", "/v1/library"],
        ["GET", "/v1/search?q=owner"],
        ["GET", `/v1/docs/${doc.id}/sharing`],
        ["POST", "/v1/docs", { title }],
        ["PUT", `/v1/docs/${doc.id}/markdown`, { markdown: "Changed with a cookie." }],
        ["PUT", `/v1/docs/${doc.id}/public`, { access: "edit" }],
        ["DELETE", `/v1/docs/${doc.id}`],
      ]) {
        const what = `${method} ${path} from ${origin}`;
        const refused = await call(method, path, { origin, headers: cookie, body });
        assert.equal(refused.status, 401, `${what}: ${JSON.stringify(refused.body).slice(0, 300)}`);
        assert.equal(refused.body.error?.code, "unauthorized", what);
      }
    }
    // And nothing happened.
    const docs = await call("GET", "/v1/docs", { headers: bearer });
    assert.equal(docs.status, 200);
    assert.deepEqual(docs.body.docs.filter(d => d.title === title), []);
    const text = await call("GET", `/v1/docs/${doc.id}/markdown`, { headers: bearer });
    assert.equal(text.body.markdown.trim(), "Only for its owner.");
  });

  test("opens a private doc no more than having no cookie does", async () => {
    for (const path of [`/v1/docs/${doc.id}`, `/v1/docs/${doc.id}/markdown`, `/v1/docs/${doc.id}/export?format=md`]) {
      const without = await call("GET", path);
      const withCookie = await call("GET", path, { headers: cookie });
      assert.ok([401, 404].includes(without.status), `${path} without a sign-in answers ${without.status}`);
      assert.equal(withCookie.status, without.status, path);
      assert.deepEqual(withCookie.body, without.body, path);
    }
  });
});

describe("answers to another website", () => {
  /** Open to every website, and never with cookies. */
  function assertNoCookies(answer, what) {
    assert.equal(answer.headers.get("access-control-allow-credentials"), null, `${what}: no Access-Control-Allow-Credentials`);
    assert.deepEqual(answer.headers.getSetCookie(), [], `${what}: sets no cookie`);
    // "*" for everyone, not the caller's own address: a browser refuses "*" for a request with cookies.
    assert.equal(answer.headers.get("access-control-allow-origin"), "*", `${what}: Access-Control-Allow-Origin`);
  }

  test("a preflight allows the call, without cookies", async () => {
    for (const [method, path] of [["GET", "/v1/me"], ["POST", "/v1/docs"], ["PUT", `/v1/docs/${doc.id}/markdown`], ["PATCH", `/v1/docs/${doc.id}`], ["DELETE", `/v1/docs/${doc.id}`]]) {
      const answer = await call("OPTIONS", path, { headers: { "access-control-request-method": method, "access-control-request-headers": "authorization,content-type" } });
      const what = `the preflight for ${method} ${path}`;
      assert.ok(answer.status === 200 || answer.status === 204, `${what} answers ${answer.status}`);
      assertNoCookies(answer, what);
      assert.match(answer.headers.get("access-control-allow-methods") ?? "", new RegExp(`\\b${method}\\b`), what);
      assert.match(answer.headers.get("access-control-allow-headers") ?? "", /\bauthorization\b/i, what);
    }
  });

  test("a normal answer comes without cookies, whether it is a success or a refusal", async () => {
    const expect = async (status, method, path, options) => {
      const answer = await call(method, path, options);
      const what = `${method} ${path} (${status})`;
      assert.equal(answer.status, status, `${what} answers ${answer.status}: ${JSON.stringify(answer.body).slice(0, 300)}`);
      assertNoCookies(answer, what);
      return answer;
    };
    await expect(200, "GET", "/healthz");
    await expect(200, "GET", "/openapi.json");
    await expect(200, "GET", "/v1/me", { headers: bearer });
    await expect(200, "GET", `/v1/docs/${doc.id}`, { headers: bearer });
    const made = await expect(201, "POST", "/v1/docs", { headers: bearer, body: { title: `Public ${unique()}`, markdown: "For everyone." } });
    await expect(200, "PUT", `/v1/docs/${made.body.id}/public`, { headers: bearer, body: { access: "view" } });
    await expect(200, "GET", `/v1/docs/${made.body.id}/markdown`);
    await expect(200, "GET", `/v1/docs/${made.body.id}/markdown`, { headers: cookie });
    await expect(401, "GET", "/v1/me");
    await expect(401, "GET", "/v1/me", { headers: cookie });
    await expect(401, "GET", "/v1/me", { headers: { authorization: "Bearer not-a-token" } });
    await expect(404, "GET", "/v1/docs/d_doesnotexist", { headers: bearer });
  });
});

describe("the website, which does use a cookie", () => {
  test("answers a signed-in call from another website without letting that website read it", async () => {
    const answer = await call("GET", `/api/v1/docs/${doc.id}`, { base: env.web, headers: cookie });
    assert.equal(answer.status, 200);
    assert.equal(answer.body.id, doc.id, "a private doc, so this matters");
    assert.equal(answer.headers.get("access-control-allow-origin"), null);
    assert.equal(answer.headers.get("access-control-allow-credentials"), null);
    const preflight = await call("OPTIONS", `/api/v1/docs/${doc.id}`, { base: env.web, headers: { "access-control-request-method": "DELETE" } });
    assert.equal(preflight.headers.get("access-control-allow-origin"), null);
    assert.equal(preflight.headers.get("access-control-allow-credentials"), null);
  });
});
