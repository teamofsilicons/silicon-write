"use client";

/**
 * Unsaved live edits kept in IndexedDB per account and document until the server confirms them.
 *
 * Each browser tab/session stores its own raw Yjs updates keyed by `(account, docId, sessionId, rev)`:
 * - Yjs updates carry their original client id and clock, so replaying them on reopen is idempotent
 *   (the text appears once, never twice) and merges cleanly with concurrent edits from others.
 * - Deleting only confirmed revisions for one session never wipes another tab's unsaved offline edits.
 * - Queries always filter by account UUID so another account never sees or sends them.
 * - Records expire after 7 days so abandoned drafts are not kept forever.
 */
import * as Y from "yjs";

export const DRAFT_MAX_AGE_MS = 7 * 24 * 60 * 60_000;
const DB_NAME = "silicon-write-unsaved";
const DB_VERSION = 1;
const STORE_NAME = "updates";
const INDEX_ACCOUNT = "by_account";
const INDEX_ACCOUNT_DOC = "by_account_doc";

export interface DraftRecord {
  id?: number;
  account: string;
  docId: string;
  sessionId: string;
  rev: number;
  update: Uint8Array;
  createdAt: number;
}

export interface DraftStore {
  put(record: Omit<DraftRecord, "id">): Promise<number>;
  list(account: string, docId: string): Promise<DraftRecord[]>;
  removeIds(ids: readonly number[]): Promise<void>;
  removeSessionUpTo(account: string, docId: string, sessionId: string, maxRev: number): Promise<void>;
  removeDoc(account: string, docId: string): Promise<void>;
  clearAccount(account: string): Promise<void>;
  hasAny(account: string): Promise<boolean>;
}

function asBytes(value: unknown): Uint8Array | null {
  if (value instanceof Uint8Array) return value;
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  return null;
}

function normalizeRecord(raw: unknown): DraftRecord | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  const update = asBytes(r.update);
  if (
    typeof r.account !== "string" || !r.account
    || typeof r.docId !== "string" || !r.docId
    || typeof r.sessionId !== "string" || !r.sessionId
    || typeof r.rev !== "number" || !Number.isFinite(r.rev)
    || typeof r.createdAt !== "number" || !Number.isFinite(r.createdAt)
    || !update
  ) return null;
  const id = typeof r.id === "number" ? r.id : undefined;
  return { id, account: r.account, docId: r.docId, sessionId: r.sessionId, rev: r.rev, update, createdAt: r.createdAt };
}

function reqPromise<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

function txDone(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB transaction aborted"));
  });
}

export class IndexedDBDraftStore implements DraftStore {
  private dbPromise: Promise<IDBDatabase> | null = null;

  constructor(
    private readonly factory: () => IDBFactory | undefined = () => (typeof indexedDB === "undefined" ? undefined : indexedDB),
    private readonly dbName = DB_NAME,
    private readonly now = Date.now,
  ) {}

  private open(): Promise<IDBDatabase | null> {
    const idb = this.factory();
    if (!idb) return Promise.resolve(null);
    if (!this.dbPromise) {
      this.dbPromise = new Promise<IDBDatabase>((resolve, reject) => {
        const req = idb.open(this.dbName, DB_VERSION);
        req.onupgradeneeded = () => {
          const db = req.result;
          const store = db.objectStoreNames.contains(STORE_NAME)
            ? req.transaction!.objectStore(STORE_NAME)
            : db.createObjectStore(STORE_NAME, { keyPath: "id", autoIncrement: true });
          if (!store.indexNames.contains(INDEX_ACCOUNT)) store.createIndex(INDEX_ACCOUNT, "account", { unique: false });
          if (!store.indexNames.contains(INDEX_ACCOUNT_DOC)) store.createIndex(INDEX_ACCOUNT_DOC, ["account", "docId"], { unique: false });
        };
        req.onsuccess = () => {
          const db = req.result;
          db.onversionchange = () => { db.close(); this.dbPromise = null; };
          db.onclose = () => { this.dbPromise = null; };
          resolve(db);
        };
        req.onerror = () => { this.dbPromise = null; reject(req.error); };
        req.onblocked = () => { this.dbPromise = null; reject(new Error("IndexedDB open blocked")); };
      });
    }
    return this.dbPromise.catch(() => { this.dbPromise = null; return null; });
  }

  async put(record: Omit<DraftRecord, "id">): Promise<number> {
    const db = await this.open();
    if (!db) return -1;
    const tx = db.transaction(STORE_NAME, "readwrite");
    const store = tx.objectStore(STORE_NAME);
    const id = await reqPromise(store.put({
      account: record.account,
      docId: record.docId,
      sessionId: record.sessionId,
      rev: record.rev,
      update: new Uint8Array(record.update),
      createdAt: record.createdAt,
    }));
    await txDone(tx);
    return Number(id);
  }

  async list(account: string, docId: string): Promise<DraftRecord[]> {
    const db = await this.open();
    if (!db) return [];
    const tx = db.transaction(STORE_NAME, "readonly");
    const index = tx.objectStore(STORE_NAME).index(INDEX_ACCOUNT_DOC);
    const raw = await reqPromise(index.getAll([account, docId]));
    await txDone(tx);
    const rows: DraftRecord[] = [];
    for (const item of raw) {
      const normalized = normalizeRecord(item);
      if (normalized) rows.push(normalized);
    }
    rows.sort((a, b) => (a.id ?? 0) - (b.id ?? 0));
    return rows;
  }

  async removeIds(ids: readonly number[]): Promise<void> {
    if (!ids.length) return;
    const db = await this.open();
    if (!db) return;
    const tx = db.transaction(STORE_NAME, "readwrite");
    const store = tx.objectStore(STORE_NAME);
    for (const id of ids) store.delete(id);
    await txDone(tx);
  }

  async removeSessionUpTo(account: string, docId: string, sessionId: string, maxRev: number): Promise<void> {
    const db = await this.open();
    if (!db) return;
    const tx = db.transaction(STORE_NAME, "readwrite");
    const store = tx.objectStore(STORE_NAME);
    const raw = await reqPromise(store.index(INDEX_ACCOUNT_DOC).getAll([account, docId]));
    for (const item of raw) {
      const rec = normalizeRecord(item);
      if (rec && rec.id !== undefined && rec.sessionId === sessionId && rec.rev <= maxRev) store.delete(rec.id);
    }
    await txDone(tx);
  }

  async removeDoc(account: string, docId: string): Promise<void> {
    const db = await this.open();
    if (!db) return;
    const tx = db.transaction(STORE_NAME, "readwrite");
    const store = tx.objectStore(STORE_NAME);
    const keys = await reqPromise(store.index(INDEX_ACCOUNT_DOC).getAllKeys([account, docId]));
    for (const key of keys) store.delete(key);
    await txDone(tx);
  }

  async clearAccount(account: string): Promise<void> {
    const db = await this.open();
    if (!db) return;
    const tx = db.transaction(STORE_NAME, "readwrite");
    const store = tx.objectStore(STORE_NAME);
    const keys = await reqPromise(store.index(INDEX_ACCOUNT).getAllKeys(account));
    for (const key of keys) store.delete(key);
    await txDone(tx);
  }

  async hasAny(account: string): Promise<boolean> {
    const db = await this.open();
    if (!db) return false;
    const tx = db.transaction(STORE_NAME, "readonly");
    const raw = await reqPromise(tx.objectStore(STORE_NAME).index(INDEX_ACCOUNT).getAll(account));
    await txDone(tx);
    const now = this.now();
    const expired: number[] = [];
    let live = false;
    for (const item of raw) {
      const rec = normalizeRecord(item);
      if (!rec) continue;
      if (now - rec.createdAt > DRAFT_MAX_AGE_MS) {
        if (rec.id !== undefined) expired.push(rec.id);
      } else {
        live = true;
      }
    }
    if (expired.length) void this.removeIds(expired).catch(() => undefined);
    return live;
  }
}

export function createMemoryDraftStore(now = Date.now): DraftStore {
  let nextId = 1;
  const rows = new Map<number, DraftRecord>();
  return {
    async put(record) {
      const id = nextId++;
      rows.set(id, { ...record, id, update: new Uint8Array(record.update) });
      return id;
    },
    async list(account, docId) {
      const out: DraftRecord[] = [];
      for (const row of rows.values()) {
        if (row.account === account && row.docId === docId) out.push({ ...row, update: new Uint8Array(row.update) });
      }
      out.sort((a, b) => (a.id ?? 0) - (b.id ?? 0));
      return out;
    },
    async removeIds(ids) {
      for (const id of ids) rows.delete(id);
    },
    async removeSessionUpTo(account, docId, sessionId, maxRev) {
      for (const [id, row] of rows) {
        if (row.account === account && row.docId === docId && row.sessionId === sessionId && row.rev <= maxRev) rows.delete(id);
      }
    },
    async removeDoc(account, docId) {
      for (const [id, row] of rows) {
        if (row.account === account && row.docId === docId) rows.delete(id);
      }
    },
    async clearAccount(account) {
      for (const [id, row] of rows) {
        if (row.account === account) rows.delete(id);
      }
    },
    async hasAny(account) {
      const t = now();
      for (const [id, row] of [...rows]) {
        if (row.account !== account) continue;
        if (t - row.createdAt > DRAFT_MAX_AGE_MS) rows.delete(id);
        else return true;
      }
      return false;
    },
  };
}

const defaultIdbStore = new IndexedDBDraftStore();

function activeStore(): DraftStore {
  const override = (globalThis as { __siliconWriteDraftStore?: DraftStore }).__siliconWriteDraftStore;
  return override ?? defaultIdbStore;
}

export const offlineDrafts: DraftStore = {
  put: record => activeStore().put(record),
  list: (account, docId) => activeStore().list(account, docId),
  removeIds: ids => activeStore().removeIds(ids),
  removeSessionUpTo: (account, docId, sessionId, maxRev) => activeStore().removeSessionUpTo(account, docId, sessionId, maxRev),
  removeDoc: (account, docId) => activeStore().removeDoc(account, docId),
  clearAccount: account => activeStore().clearAccount(account),
  hasAny: account => activeStore().hasAny(account),
};

interface YjsItemLike {
  id: { client: number; clock: number };
  length: number;
  deleted: boolean;
  content: unknown;
  right: YjsItemLike | null;
}

function walkUnsavedBlocks(node: { _start: YjsItemLike | null }, sv: Map<number, number>, blocks: string[]): void {
  let item = node._start;
  while (item) {
    if (!item.deleted && item.content instanceof Y.ContentType) {
      const child = item.content.type;
      if (child instanceof Y.XmlText) {
        let ti = (child as unknown as { _start: YjsItemLike | null })._start;
        let text = "";
        while (ti) {
          if (!ti.deleted) {
            const known = sv.get(ti.id.client) ?? 0;
            if (ti.id.clock + ti.length > known) {
              if (ti.content instanceof Y.ContentString) {
                const start = Math.max(0, known - ti.id.clock);
                text += ti.content.str.slice(start);
              } else if (ti.content instanceof Y.ContentType && ti.content.type instanceof Y.XmlElement && ti.content.type.nodeName === "hardBreak") {
                text += "\n";
              }
            }
          }
          ti = ti.right;
        }
        if (text.trim()) blocks.push(text.trim());
      } else if (child instanceof Y.XmlElement || child instanceof Y.XmlFragment) {
        walkUnsavedBlocks(child as unknown as { _start: YjsItemLike | null }, sv, blocks);
      }
    }
    item = item.right;
  }
}

/** Extracts surviving text added locally beyond `serverStateVector`, in document order. */
export function extractUnsavedText(doc: Y.Doc, serverStateVector: Uint8Array | Map<number, number>): string {
  const sv = serverStateVector instanceof Map ? serverStateVector : Y.decodeStateVector(serverStateVector);
  const blocks: string[] = [];
  walkUnsavedBlocks(doc.getXmlFragment("default") as unknown as { _start: YjsItemLike | null }, sv, blocks);
  return blocks.join("\n\n").trim();
}

/** True when `doc` differs from `serverDoc` (insertions or deletions). */
export function hasUnsavedChangesBeyond(doc: Y.Doc, serverDoc: Y.Doc): boolean {
  return !Y.equalSnapshots(Y.snapshot(doc), Y.snapshot(serverDoc));
}

/** Extracts surviving typed text directly from raw Yjs updates when the server doc is unavailable (e.g. 403/404). */
export function extractTextFromUpdates(updates: readonly Uint8Array[]): string {
  if (!updates.length) return "";
  let decoded: ReturnType<typeof Y.decodeUpdate>;
  try {
    decoded = Y.decodeUpdate(updates.length === 1 ? updates[0]! : Y.mergeUpdates([...updates]));
  } catch {
    return "";
  }
  const isDeleted = (client: number, clock: number): boolean => {
    const items = decoded.ds.clients.get(client);
    if (!items) return false;
    for (const range of items) {
      if (clock >= range.clock && clock < range.clock + range.len) return true;
    }
    return false;
  };
  const blocks: string[] = [];
  let current = "";
  const flush = () => {
    const trimmed = current.trim();
    if (trimmed) blocks.push(trimmed);
    current = "";
  };
  for (const struct of decoded.structs) {
    if (!(struct instanceof Y.Item)) continue;
    if (struct.content instanceof Y.ContentString) {
      const str = struct.content.str;
      for (let i = 0; i < str.length; i++) {
        if (!isDeleted(struct.id.client, struct.id.clock + i)) current += str[i];
      }
    } else if (struct.content instanceof Y.ContentType && current) {
      flush();
    }
  }
  flush();
  return blocks.join("\n\n").trim();
}

/** Reads any non-expired unsaved text for `(account, docId)` and deletes those drafts so they are not kept forever. */
export async function consumeUnsavedDraftText(account: string, docId: string, store: DraftStore = offlineDrafts): Promise<string> {
  if (!account || !docId) return "";
  const rows = await store.list(account, docId).catch(() => []);
  if (!rows.length) return "";
  const now = Date.now();
  const liveUpdates = rows.filter(row => now - row.createdAt <= DRAFT_MAX_AGE_MS).map(row => row.update);
  await store.removeDoc(account, docId).catch(() => undefined);
  return extractTextFromUpdates(liveUpdates);
}
