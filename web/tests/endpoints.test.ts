/** Where the site finds other apps, and the PDF address other frontends are sent to. */
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, beforeEach, test } from "node:test";
import { NextRequest } from "next/server";
import { GET as pdf, OPTIONS as pdfOptions } from "../app/api/v1/docs/[id]/beautiful-pdf/route";
import { GET as signIn } from "../app/auth/sign-in/route";
import { GET as apiDescription } from "../app/reference/api.yaml/route";
import { upload } from "../lib/client/api";
import { accountsOrigin } from "../lib/server/accounts";
import { siteLinks } from "../lib/server/site";
import { applyTestEnv, json, mockFetch } from "./env";

let restore: () => void = () => undefined;
beforeEach(() => applyTestEnv());
afterEach(() => { restore(); restore = () => undefined; });

const start = () => signIn(new NextRequest("http://127.0.0.1:4260/auth/sign-in", { headers: { host: "127.0.0.1:4260" } }));
const company = (backend: string) => applyTestEnv({ SILICON_ACCOUNTS_URL: undefined, SILICON_ACCOUNTS_BACKEND_URL: backend });

test("with only an Accounts backend set, its own answer says where to sign in", async () => {
  company("https://backend.accounts.one.example");
  const mock = mockFetch(() => json(200, { issuer: "https://a-name.example", authorization_endpoint: "https://accounts.one.example/authorize" }));
  restore = mock.restore;
  const target = new URL((await start()).headers.get("location")!);
  assert.equal(`${target.origin}${target.pathname}`, "https://accounts.one.example/authorize");
  assert.equal(target.searchParams.get("app_id"), "webkit");
  assert.equal(await accountsOrigin(), "https://accounts.one.example");
  assert.deepEqual(mock.calls.map(call => call.url), ["https://backend.accounts.one.example/.well-known/openid-configuration"], "asked once");
});

test("an unreachable or unsafe Accounts backend stops the sign-in with a page that says so", async () => {
  for (const [backend, answer] of [
    ["https://backend.accounts.two.example", () => { throw new TypeError("fetch failed"); }],
    ["https://backend.accounts.three.example", () => json(200, { authorization_endpoint: "http://accounts.three.example/authorize" })],
    ["https://backend.accounts.four.example", () => json(200, { authorization_endpoint: "javascript:alert(1)" })],
  ] as const) {
    company(backend);
    const mock = mockFetch(answer);
    const response = await start();
    mock.restore();
    assert.equal(response.headers.get("location"), "http://127.0.0.1:4260/sign-in?error=accounts_unreachable");
    assert.equal(response.headers.get("set-cookie"), null);
  }
  const mock = mockFetch(() => { throw new Error("a page waited for an Accounts that is down"); });
  restore = mock.restore;
  assert.equal(await accountsOrigin(), "https://backend.accounts.four.example");
  company("https://backend.accounts.teamofsilicons.com");
  assert.equal(await accountsOrigin(), "https://accounts.teamofsilicons.com");
  assert.equal(mock.calls.length, 0);
});

test("links to other apps' pages follow the settings", async () => {
  applyTestEnv({ SILICON_ACCOUNTS_URL: "https://accounts.example.com", SILICON_APPS_URL: "https://apps.example.com", SILICON_ORGANIZATIONS_URL: "https://organizations.example.com", SILICON_TING_URL: "https://ting.example.com" });
  assert.deepEqual(await siteLinks(), {
    accounts: "https://accounts.example.com", store: "https://apps.example.com/apps/write",
    organizations: "https://organizations.example.com/", tingInbox: "https://ting.example.com/#inbox",
  });
  assert.equal(apiDescription().headers.get("location"), "http://127.0.0.1:4261/openapi.json");
});

test("a PDF ticket reads the doc from the service without this site's cookies, for any frontend", async () => {
  const mock = mockFetch(() => json(403, { error: { code: "email_required", message: "Enter your email to view this file." } }));
  restore = mock.restore;
  const get = (query: string) => pdf(new NextRequest(`http://127.0.0.1:4260/api/v1/docs/d_1/beautiful-pdf?theme=dark&ticket=${query}`, { headers: { cookie: "webkit_session=x", origin: "null" } }), { params: Promise.resolve({ id: "d_1" }) });
  const refused = await get("abc.def");
  assert.equal(refused.status, 403);
  assert.equal(((await refused.json()) as { error: { code: string } }).error.code, "email_required");
  assert.equal(refused.headers.get("access-control-allow-origin"), "*");
  assert.equal(refused.headers.get("access-control-allow-credentials"), null);
  assert.equal(mock.calls[0]!.url, "http://127.0.0.1:4261/v1/docs/d_1/beautiful-pdf/source?ticket=abc.def");
  assert.equal(new Headers(mock.calls[0]!.init.headers).get("cookie"), null);
  const preflight = (query: string) => pdfOptions(new NextRequest(`http://127.0.0.1:4260/api/v1/docs/d_1/beautiful-pdf${query}`, { method: "OPTIONS" }));
  assert.equal(preflight("?ticket=abc.def").headers.get("access-control-allow-origin"), "*");
  assert.equal(preflight("").headers.get("access-control-allow-origin"), null, "this site's own downloads stay on this site");
});

test("a file goes from the browser straight to the service, at an address this site only asked for", async () => {
  const mock = mockFetch(url => url === "/api/v1/uploads"
    ? json(200, { url: "http://127.0.0.1:4261/v1/docs/import?ticket=abc.def", expires_in: 120 })
    : json(201, { id: "d_new" }));
  restore = mock.restore;
  const form = new FormData();
  assert.deepEqual(await upload("/v1/docs/import", form), { id: "d_new" });
  const [asked, sent] = mock.calls;
  assert.equal(asked!.init.body, '{"path":"/v1/docs/import"}');
  assert.equal(sent!.url, "http://127.0.0.1:4261/v1/docs/import?ticket=abc.def");
  assert.equal(sent!.init.body, form);
  assert.equal(sent!.init.credentials, "omit");
  assert.equal(new Headers(sent!.init.headers).get("authorization"), null);
});

test("no other file spells out a teamofsilicons.com address", () => {
  const files = ["proxy.ts", "next.config.ts", ...["app", "lib", "components"].flatMap(root =>
    readdirSync(join(process.cwd(), root), { recursive: true, encoding: "utf8" }).filter(file => /\.tsx?$/.test(file)).map(file => join(root, file)))];
  const spelled = files.filter(file => file !== join("lib", "endpoints.ts") && /https?:\/\/[a-z.-]*teamofsilicons\.com/.test(readFileSync(join(process.cwd(), file), "utf8")));
  assert.deepEqual(spelled, []);
});
