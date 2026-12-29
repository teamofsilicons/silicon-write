import assert from "node:assert/strict";
import { test } from "node:test";
import * as Y from "yjs";
import {
  DRAFT_MAX_AGE_MS,
  IndexedDBDraftStore,
  consumeUnsavedDraftText,
  createMemoryDraftStore,
  extractTextFromUpdates,
  extractUnsavedText,
  hasUnsavedChangesBeyond,
} from "../lib/write/offline-drafts";

/** Minimal in-memory IDBFactory shim to test IndexedDBDraftStore directly in Node. */
function fakeIndexedDB(): IDBFactory {
  type Row = Record<string, unknown>;
  const stores = new Map<string, { nextId: number; rows: Map<number, Row>; indexes: Map<string, string | string[]> }>();

  const makeReq = <T,>(run: () => T): IDBRequest<T> => {
    const req = { result: undefined as T, error: null as DOMException | null, onsuccess: null as (() => void) | null, onerror: null as (() => void) | null };
    queueMicrotask(() => {
      try {
        req.result = run();
        req.onsuccess?.();
      } catch (error) {
        req.error = error as DOMException;
        req.onerror?.();
      }
    });
    return req as unknown as IDBRequest<T>;
  };

  const matchKey = (row: Row, keyPath: string | string[], target: unknown): boolean => {
    if (Array.isArray(keyPath)) {
      if (!Array.isArray(target) || target.length !== keyPath.length) return false;
      return keyPath.every((field, i) => row[field] === target[i]);
    }
    return row[keyPath] === target;
  };

  const open = (name: string) => {
    const req = {
      result: null as unknown as IDBDatabase,
      error: null as DOMException | null,
      transaction: null as unknown as IDBTransaction,
      onupgradeneeded: null as (() => void) | null,
      onsuccess: null as (() => void) | null,
      onerror: null as (() => void) | null,
      onblocked: null as (() => void) | null,
    };
    queueMicrotask(() => {
      const storeKey = `${name}:updates`;
      const existed = stores.has(storeKey);
      const makeObjectStore = (storeName: string) => {
        const key = `${name}:${storeName}`;
        let state = stores.get(key);
        if (!state) {
          state = { nextId: 1, rows: new Map(), indexes: new Map() };
          stores.set(key, state);
        }
        const st = state;
        return {
          indexNames: { contains: (idx: string) => st.indexes.has(idx) },
          createIndex: (idx: string, keyPath: string | string[]) => { st.indexes.set(idx, keyPath); },
          put: (value: Row) => makeReq(() => {
            const id = typeof value.id === "number" ? value.id : st.nextId++;
            st.rows.set(id, { ...value, id });
            return id;
          }),
          delete: (id: number) => makeReq(() => { st.rows.delete(id); return undefined; }),
          index: (idx: string) => {
            const keyPath = st.indexes.get(idx)!;
            return {
              getAll: (query: unknown) => makeReq(() => [...st.rows.values()].filter(r => matchKey(r, keyPath, query))),
              getAllKeys: (query: unknown) => makeReq(() => [...st.rows.entries()].filter(([, r]) => matchKey(r, keyPath, query)).map(([k]) => k)),
            };
          },
        };
      };
      const db = {
        objectStoreNames: { contains: (n: string) => stores.has(`${name}:${n}`) },
        createObjectStore: (n: string) => makeObjectStore(n),
        transaction: (storeName: string) => {
          const tx = {
            oncomplete: null as (() => void) | null,
            onerror: null as (() => void) | null,
            onabort: null as (() => void) | null,
            objectStore: () => makeObjectStore(storeName),
          };
          setTimeout(() => tx.oncomplete?.(), 0);
          return tx as unknown as IDBTransaction;
        },
        close: () => undefined,
        onversionchange: null as (() => void) | null,
        onclose: null as (() => void) | null,
      } as unknown as IDBDatabase;
      req.result = db;
      if (!existed) {
        req.transaction = db.transaction("updates", "versionchange");
        req.onupgradeneeded?.();
      }
      req.onsuccess?.();
    });
    return req as unknown as IDBOpenDBRequest;
  };

  return { open } as unknown as IDBFactory;
}

function makeDoc(text: string): Y.Doc {
  const doc = new Y.Doc();
  const p = new Y.XmlElement("paragraph");
  const t = new Y.XmlText();
  t.insert(0, text);
  p.insert(0, [t]);
  doc.getXmlFragment("default").insert(0, [p]);
  return doc;
}

test("IndexedDBDraftStore scopes drafts per account and doc, isolates sessions, and clears on sign-out", async () => {
  let now = 1_000_000;
  const store = new IndexedDBDraftStore(() => fakeIndexedDB(), "test-db", () => now);

  await store.put({ account: "acc-a", docId: "d_1", sessionId: "tab-1", rev: 1, update: new Uint8Array([1, 2]), createdAt: now });
  await store.put({ account: "acc-a", docId: "d_1", sessionId: "tab-1", rev: 2, update: new Uint8Array([3, 4]), createdAt: now });
  await store.put({ account: "acc-a", docId: "d_1", sessionId: "tab-2", rev: 1, update: new Uint8Array([5, 6]), createdAt: now });
  await store.put({ account: "acc-b", docId: "d_1", sessionId: "tab-b", rev: 1, update: new Uint8Array([7, 8]), createdAt: now });

  assert.equal(await store.hasAny("acc-a"), true);
  assert.equal(await store.hasAny("acc-b"), true);
  assert.equal(await store.hasAny("acc-c"), false);

  // Another account only sees its own draft.
  const bRows = await store.list("acc-b", "d_1");
  assert.equal(bRows.length, 1);
  assert.deepEqual([...bRows[0]!.update], [7, 8]);

  // Tab 1 confirming rev 1 deletes only tab-1 rev <= 1, leaving tab-1 rev 2 and tab-2 untouched.
  await store.removeSessionUpTo("acc-a", "d_1", "tab-1", 1);
  const aRows = await store.list("acc-a", "d_1");
  assert.deepEqual(aRows.map(r => [r.sessionId, r.rev]), [["tab-1", 2], ["tab-2", 1]]);

  // Signing out acc-a removes all of acc-a's drafts without touching acc-b.
  await store.clearAccount("acc-a");
  assert.equal(await store.hasAny("acc-a"), false);
  assert.deepEqual(await store.list("acc-a", "d_1"), []);
  assert.equal((await store.list("acc-b", "d_1")).length, 1);

  // Expired drafts are not kept forever.
  now += DRAFT_MAX_AGE_MS + 1;
  assert.equal(await store.hasAny("acc-b"), false);
});

test("extractUnsavedText captures only surviving locally typed text in document order", () => {
  const server = makeDoc("Hello world.");
  const sv = Y.encodeStateVector(server);
  const client = new Y.Doc();
  Y.applyUpdate(client, Y.encodeStateAsUpdate(server));

  const root = client.getXmlFragment("default");
  const p1 = root.get(0) as Y.XmlElement;
  const t1 = p1.get(0) as Y.XmlText;
  t1.insert(5, " dear");
  t1.insert(10, " typo");
  t1.delete(10, 5); // backspaced

  const p2 = new Y.XmlElement("paragraph");
  const t2 = new Y.XmlText();
  t2.insert(0, "Second line.");
  p2.insert(0, [t2]);
  root.insert(1, [p2]);

  assert.equal(extractUnsavedText(client, sv), "dear\n\nSecond line.");
  assert.equal(hasUnsavedChangesBeyond(client, server), true);
  assert.equal(hasUnsavedChangesBeyond(server, server), false);
});

test("extractTextFromUpdates and consumeUnsavedDraftText recover typed text without the server doc and delete the draft", async () => {
  const server = makeDoc("Start");
  const client = new Y.Doc();
  Y.applyUpdate(client, Y.encodeStateAsUpdate(server));
  const updates: Uint8Array[] = [];
  client.on("update", u => updates.push(new Uint8Array(u)));

  const t = (client.getXmlFragment("default").get(0) as Y.XmlElement).get(0) as Y.XmlText;
  t.insert(t.length, " hello");
  t.insert(t.length, "X");
  t.delete(t.length - 1, 1);
  t.insert(t.length, " world");

  assert.equal(extractTextFromUpdates(updates), "hello world");

  const store = createMemoryDraftStore();
  for (let i = 0; i < updates.length; i++) {
    await store.put({ account: "acc-a", docId: "d_9", sessionId: "s1", rev: i + 1, update: updates[i]!, createdAt: Date.now() });
  }
  const recovered = await consumeUnsavedDraftText("acc-a", "d_9", store);
  assert.equal(recovered, "hello world");
  assert.deepEqual(await store.list("acc-a", "d_9"), [], "draft is deleted after being offered to copy");
  assert.equal(await store.hasAny("acc-a"), false);
});
