/**
 * Unsaved edits in IndexedDB, multi-tab isolation, recovery after refusal or lost write access,
 * account isolation, and sign-out warning + cleanup — all in a real browser.
 */
import { expect, test, type Browser, type BrowserContext, type Page, type WebSocketRoute } from "@playwright/test";
import * as encoding from "lib0/encoding";
import { accountsSession, runAccounts, sameOrigin, sessionOf, signIn, type Who } from "./support";
import { docSyncState } from "./doc-support";

interface Account {
  uuid: string;
  id: string;
  kind: "carbon" | "silicon";
  display_name: string;
  pfp_url?: string | null;
}

interface Doc {
  id: string;
  title: string;
}

const tag = () => `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;

async function signedIn(browser: Browser, who: Who): Promise<{ context: BrowserContext; page: Page; account: Account }> {
  const accounts = runAccounts();
  const context = await accountsSession(browser, who);
  const page = await context.newPage();
  await signIn(page, accounts[who].email, "/library");
  const session = await sessionOf(context);
  if (!session.account) throw new Error(`${who} isn't signed in to Silicon Write`);
  return { context, page, account: { ...session.account, pfp_url: session.account.pfp_url ?? null } };
}

async function apiCall<T>(page: Page, method: "GET" | "POST" | "PATCH" | "DELETE", path: string, data?: unknown): Promise<T> {
  const response = await page.request.fetch(`/api${path}`, {
    method,
    headers: method === "GET" ? {} : sameOrigin(),
    ...(method === "GET" ? {} : { data: data ?? {} }),
  });
  const text = await response.text();
  if (!response.ok()) throw new Error(`${method} ${path} -> ${response.status()}: ${text}`);
  return (text ? JSON.parse(text) : null) as T;
}

async function newDoc(page: Page, title: string, markdown: string): Promise<Doc> {
  return apiCall<Doc>(page, "POST", "/v1/docs", { title, markdown });
}

async function markdownOf(page: Page, id: string): Promise<string> {
  const r = await page.request.get(`/api/v1/docs/${id}/markdown`);
  expect(r.ok()).toBeTruthy();
  const body = await r.text();
  try {
    const parsed = JSON.parse(body) as { markdown?: string };
    if (typeof parsed.markdown === "string") return parsed.markdown;
  } catch { /* plain markdown response */ }
  return body;
}

const editorOf = (page: Page) => page.getByRole("textbox", { name: "Doc", exact: true });

async function openDoc(page: Page, id: string): Promise<void> {
  await page.goto(`/d/${id}`);
  await expect(editorOf(page)).toBeVisible();
  await expect(docSyncState(page)).toHaveAccessibleName("Connected and synced", { timeout: 20_000 });
}

async function caretAtEnd(page: Page): Promise<void> {
  const ed = editorOf(page);
  await ed.click();
  await page.evaluate(() => {
    const el = document.querySelector(".ProseMirror");
    if (!el) return;
    const range = document.createRange();
    range.selectNodeContents(el);
    range.collapse(false);
    const sel = window.getSelection();
    sel?.removeAllRanges();
    sel?.addRange(range);
  });
}

async function idbDraftCount(page: Page, accountUuid?: string): Promise<number> {
  return page.evaluate(async acct => {
    const open = () => new Promise<IDBDatabase | null>((resolve, reject) => {
      const req = indexedDB.open("silicon-write-unsaved", 1);
      req.onupgradeneeded = () => {
        const db = req.result;
        const store = db.objectStoreNames.contains("updates")
          ? req.transaction!.objectStore("updates")
          : db.createObjectStore("updates", { keyPath: "id", autoIncrement: true });
        if (!store.indexNames.contains("by_account")) store.createIndex("by_account", "account", { unique: false });
        if (!store.indexNames.contains("by_account_doc")) store.createIndex("by_account_doc", ["account", "docId"], { unique: false });
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error);
    });
    const db = await open();
    if (!db) return 0;
    try {
      const tx = db.transaction("updates", "readonly");
      const store = tx.objectStore("updates");
      const req = acct ? store.index("by_account").getAll(acct) : store.getAll();
      return await new Promise<number>((resolve, reject) => {
        req.onsuccess = () => resolve((req.result as unknown[]).length);
        req.onerror = () => reject(req.error);
      });
    } finally {
      db.close();
    }
  }, accountUuid);
}

test.describe("Text is never lost (IndexedDB offline persistence and recovery)", () => {
  test("kill the tab offline, open again: the text is there once, not twice, and merges with others", async ({ browser }) => {
    const carbon = await signedIn(browser, "carbon");
    const friend = await signedIn(browser, "friend");
    try {
      const doc = await newDoc(carbon.page, `Offline kill ${tag()}`, "Start.");
      await apiCall(carbon.page, "POST", `/v1/docs/${doc.id}/sharing`, { to: friend.account.id, role: "editor" });

      let online = true;
      const sockets: WebSocketRoute[] = [];
      await carbon.page.routeWebSocket(/\/v1\/live\//, ws => {
        if (!online) return ws.close({ code: 4000, reason: "offline" });
        sockets.push(ws);
        ws.connectToServer();
      });

      await openDoc(carbon.page, doc.id);
      online = false;
      for (const ws of sockets.splice(0)) await ws.close({ code: 4000, reason: "dropped" });
      await expect(docSyncState(carbon.page)).toContainText(/Offline|Connecting/);

      await caretAtEnd(carbon.page);
      await carbon.page.keyboard.type(" Typed-offline.");
      await expect.poll(() => idbDraftCount(carbon.page, carbon.account.uuid)).toBeGreaterThan(0);

      // Someone else edits while this tab is offline.
      await apiCall(friend.page, "POST", `/v1/docs/${doc.id}/edits`, { edits: [{ old: "Start.", new: "Start (from friend)." }] });

      // Kill the tab while still offline.
      await carbon.page.close();

      // Reopen in a brand-new tab once online.
      const reopened = await carbon.context.newPage();
      await openDoc(reopened, doc.id);
      await expect.poll(() => markdownOf(reopened, doc.id)).toBe("Start (from friend). Typed-offline.\n");
      await expect(editorOf(reopened)).toHaveText("Start (from friend). Typed-offline.");
      await expect.poll(() => idbDraftCount(reopened, carbon.account.uuid)).toBe(0);
    } finally {
      await carbon.context.close();
      await friend.context.close();
    }
  });

  test("two tabs with the same document keep each other's unsaved edits without duplicating them", async ({ browser }) => {
    const carbon = await signedIn(browser, "carbon");
    try {
      const doc = await newDoc(carbon.page, `Two tabs ${tag()}`, "Base.");
      const tab1 = carbon.page;
      const tab2 = await carbon.context.newPage();

      let online = true;
      const sockets: WebSocketRoute[] = [];
      for (const tab of [tab1, tab2]) {
        await tab.routeWebSocket(/\/v1\/live\//, ws => {
          if (!online) return ws.close({ code: 4000, reason: "offline" });
          sockets.push(ws);
          ws.connectToServer();
        });
      }

      await openDoc(tab1, doc.id);
      await openDoc(tab2, doc.id);

      // Both tabs go offline; each edits independently.
      online = false;
      for (const ws of sockets.splice(0)) await ws.close({ code: 4000, reason: "dropped" });
      await expect(docSyncState(tab1)).toContainText(/Offline|Connecting/);
      await expect(docSyncState(tab2)).toContainText(/Offline|Connecting/);

      await caretAtEnd(tab1);
      await tab1.keyboard.type(" From-tab-1.");
      await caretAtEnd(tab2);
      await tab2.keyboard.type(" From-tab-2.");
      await expect.poll(() => idbDraftCount(tab2, carbon.account.uuid)).toBeGreaterThan(1);

      // Kill tab 1 while offline, then reconnect tab 2.
      await tab1.close();
      online = true;
      await expect(docSyncState(tab2)).toHaveAccessibleName("Connected and synced", { timeout: 20_000 });

      await expect.poll(async () => {
        const md = await markdownOf(tab2, doc.id);
        return (md.match(/From-tab-1\./g)?.length ?? 0) === 1 && (md.match(/From-tab-2\./g)?.length ?? 0) === 1;
      }).toBe(true);
      await expect.poll(() => idbDraftCount(tab2, carbon.account.uuid)).toBe(0);
    } finally {
      await carbon.context.close();
    }
  });

  test("after a refused change the document reloads cleanly, others' text stays untouched, and typed text is offered to copy", async ({ browser }) => {
    const carbon = await signedIn(browser, "carbon");
    const friend = await signedIn(browser, "friend");
    try {
      const doc = await newDoc(carbon.page, `Refused reload ${tag()}`, "Before.");
      await apiCall(carbon.page, "POST", `/v1/docs/${doc.id}/sharing`, { to: friend.account.id, role: "editor" });

      let refuseOnce = false;
      await carbon.page.routeWebSocket(/\/v1\/live\//, ws => {
        const server = ws.connectToServer();
        ws.onMessage(message => {
          const bytes = Buffer.from(message);
          if (refuseOnce && bytes[0] === 0 && (bytes[1] === 1 || bytes[1] === 2) && bytes.length > 4) {
            refuseOnce = false;
            const encoder = encoding.createEncoder();
            encoding.writeVarUint(encoder, 100);
            encoding.writeVarUint8Array(encoder, new TextEncoder().encode(JSON.stringify({
              type: "rejected",
              reason: "That change contains content the editor can't read.",
            })));
            ws.send(Buffer.from(encoding.toUint8Array(encoder)));
          } else {
            server.send(message);
          }
        });
      });

      await openDoc(carbon.page, doc.id);
      await apiCall(friend.page, "POST", `/v1/docs/${doc.id}/edits`, { edits: [{ old: "Before.", new: "Before (friend)." }] });
      await expect(editorOf(carbon.page)).toHaveText("Before (friend).");

      await caretAtEnd(carbon.page);
      refuseOnce = true;
      await carbon.page.keyboard.insertText(" Refused-draft.");

      const warning = carbon.page.getByRole("alert").filter({ hasText: "That change contains content the editor can't read." });
      await expect(warning).toBeVisible();
      await expect(warning).toContainText("Refused-draft.");
      await expect(warning.getByRole("button", { name: "Copy unsaved text", exact: true })).toBeVisible();
      // The clean saved document is reloaded with friend's text untouched.
      await expect(editorOf(carbon.page)).toHaveText("Before (friend).");
      await expect.poll(() => idbDraftCount(carbon.page, carbon.account.uuid)).toBe(0);

      // Typing after the refusal works normally and is saved.
      await caretAtEnd(carbon.page);
      await carbon.page.keyboard.type(" Saved-after.");
      await expect(docSyncState(carbon.page)).toHaveAccessibleName("Connected and synced", { timeout: 20_000 });
      await expect.poll(() => markdownOf(carbon.page, doc.id)).toBe("Before (friend). Saved-after.\n");
    } finally {
      await carbon.context.close();
      await friend.context.close();
    }
  });

  test("lost right to write offers unsaved text to copy and does not keep it forever", async ({ browser }) => {
    const carbon = await signedIn(browser, "carbon");
    const friend = await signedIn(browser, "friend");
    try {
      const doc = await newDoc(carbon.page, `Lost write ${tag()}`, "Shared.");
      await apiCall(carbon.page, "POST", `/v1/docs/${doc.id}/sharing`, { to: friend.account.id, role: "editor" });

      let online = true;
      const sockets: WebSocketRoute[] = [];
      await friend.page.routeWebSocket(/\/v1\/live\//, ws => {
        if (!online) return ws.close({ code: 4000, reason: "offline" });
        sockets.push(ws);
        ws.connectToServer();
      });

      await openDoc(friend.page, doc.id);
      online = false;
      for (const ws of sockets.splice(0)) await ws.close({ code: 4000, reason: "dropped" });
      await expect(docSyncState(friend.page)).toContainText(/Offline|Connecting/);

      await caretAtEnd(friend.page);
      await friend.page.keyboard.type(" Lost-write-draft.");
      await expect.poll(() => idbDraftCount(friend.page, friend.account.uuid)).toBeGreaterThan(0);

      // Kill friend's tab while offline, then owner demotes friend to viewer.
      await friend.page.close();
      await apiCall(carbon.page, "POST", `/v1/docs/${doc.id}/sharing`, { to: friend.account.id, role: "viewer" });

      // Friend reopens the doc as a viewer: unsaved text is offered to copy and deleted from IndexedDB.
      const reopened = await friend.context.newPage();
      await reopened.goto(`/d/${doc.id}`);
      const warning = reopened.getByRole("alert").filter({ hasText: "Lost-write-draft." });
      await expect(warning).toBeVisible();
      await expect(warning.getByRole("button", { name: "Copy unsaved text", exact: true })).toBeVisible();
      await expect(editorOf(reopened)).toHaveText("Shared.");
      await expect.poll(() => idbDraftCount(reopened, friend.account.uuid)).toBe(0);

      // Reopening again does not show it forever.
      await reopened.reload();
      await expect(editorOf(reopened)).toHaveText("Shared.");
      await expect(reopened.getByRole("alert").filter({ hasText: "Lost-write-draft." })).toHaveCount(0);
    } finally {
      await carbon.context.close();
      await friend.context.close();
    }
  });

  test("sign-out warns when unsaved edits exist, deletes them on confirm, and another account never sees them", async ({ browser }) => {
    const carbon = await signedIn(browser, "carbon");
    try {
      const doc = await newDoc(carbon.page, `Sign-out guard ${tag()}`, "Private.");
      let online = true;
      const sockets: WebSocketRoute[] = [];
      await carbon.page.routeWebSocket(/\/v1\/live\//, ws => {
        if (!online) return ws.close({ code: 4000, reason: "offline" });
        sockets.push(ws);
        ws.connectToServer();
      });

      await openDoc(carbon.page, doc.id);
      online = false;
      for (const ws of sockets.splice(0)) await ws.close({ code: 4000, reason: "dropped" });
      await expect(docSyncState(carbon.page)).toContainText(/Offline|Connecting/);

      await caretAtEnd(carbon.page);
      await carbon.page.keyboard.type(" Unsaved-before-signout.");
      await expect.poll(() => idbDraftCount(carbon.page, carbon.account.uuid)).toBeGreaterThan(0);

      // Seed another account's draft in the same browser IndexedDB to verify strict per-account isolation.
      await carbon.page.evaluate(async ({ docId }) => {
        const db = await new Promise<IDBDatabase>((resolve, reject) => {
          const req = indexedDB.open("silicon-write-unsaved", 1);
          req.onsuccess = () => resolve(req.result);
          req.onerror = () => reject(req.error);
        });
        const tx = db.transaction("updates", "readwrite");
        tx.objectStore("updates").put({
          account: "other-account-uuid",
          docId,
          sessionId: "other-session",
          rev: 1,
          update: new Uint8Array([0, 0]),
          createdAt: Date.now(),
        });
        await new Promise<void>((resolve, reject) => { tx.oncomplete = () => resolve(); tx.onerror = () => reject(tx.error); });
        db.close();
      }, { docId: doc.id });

      // Close the offline doc tab and go to the library where AccountMenu lives.
      await carbon.page.close();
      const lib = await carbon.context.newPage();
      await lib.goto("/library");
      await expect(lib.getByRole("button", { name: /^Account menu, / })).toBeVisible();

      // First try signing out and cancel: stays signed in, drafts still kept.
      await lib.getByRole("button", { name: /^Account menu, / }).click();
      await lib.getByRole("menuitem", { name: "Sign out" }).click();
      const dialog = lib.getByRole("dialog", { name: "Sign out with unsaved changes?" });
      await expect(dialog).toBeVisible();
      await dialog.getByRole("button", { name: "Stay signed in" }).click();
      await expect(dialog).toBeHidden();
      expect(await idbDraftCount(lib, carbon.account.uuid)).toBeGreaterThan(0);

      // Sign out and confirm: signs out and deletes only carbon's drafts (leaving other-account-uuid untouched).
      await lib.getByRole("button", { name: /^Account menu, / }).click();
      await lib.getByRole("menuitem", { name: "Sign out" }).click();
      await expect(dialog).toBeVisible();
      await dialog.getByRole("button", { name: "Delete and sign out" }).click();
      await expect(lib).toHaveURL(/\/sign-in\?signed_out=1$/);
      expect(await idbDraftCount(lib, carbon.account.uuid)).toBe(0);
      expect(await idbDraftCount(lib, "other-account-uuid")).toBe(1);

      // Sign back in as carbon and reopen the doc: deleted draft is NOT restored, and other account's draft is NOT used.
      await signIn(lib, runAccounts().carbon.email, "/library");
      await openDoc(lib, doc.id);
      await expect(editorOf(lib)).toHaveText("Private.");
      expect(await markdownOf(lib, doc.id)).toBe("Private.\n");
    } finally {
      await carbon.context.close();
    }
  });
});
