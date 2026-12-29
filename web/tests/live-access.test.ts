import assert from "node:assert/strict";
import { test } from "node:test";
import * as Y from "yjs";
import { connectLive, type LiveTicket } from "../lib/write/live";
import { createMemoryDraftStore } from "../lib/write/offline-drafts";

/** A connection that never comes about, as without internet. */
class NoConnection {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  readyState = NoConnection.CONNECTING;
  binaryType = "arraybuffer";
  onclose: ((event: { code: number }) => void) | null = null;
  constructor() {
    setTimeout(() => this.close(), 0);
  }
  send() {}
  close() {
    if (this.readyState === NoConnection.CLOSED) return;
    this.readyState = NoConnection.CLOSED;
    this.onclose?.({ code: 1006 });
  }
}

/** Opens a doc with unsaved text while the site answers `status`, and returns what is left once it has said so. */
async function openWhile(status: number, code: string) {
  const before = { fetch: globalThis.fetch, WebSocket: globalThis.WebSocket };
  let asked = () => {};
  const answered = new Promise<void>(resolve => { asked = resolve; });
  globalThis.WebSocket = NoConnection as unknown as typeof WebSocket;
  globalThis.fetch = async () => {
    setTimeout(asked, 50);
    return Response.json({ error: { code, message: "No." } }, { status });
  };
  const drafts = createMemoryDraftStore();
  const typed = new Y.Doc();
  const paragraph = new Y.XmlElement("paragraph");
  typed.getXmlFragment("default").push([paragraph]);
  paragraph.push([new Y.XmlText("Typed offline")]);
  await drafts.put({ account: "a", docId: "d_1", sessionId: "earlier", rev: 1, update: Y.encodeStateAsUpdate(typed), createdAt: Date.now() });
  const live = await connectLive("d_1", {
    ticket: "t",
    url: "ws://write.test/v1/live/d_1",
    expires_at: new Date(Date.now() + 120_000).toISOString(),
    role: "editor",
    account: { uuid: "a", id: "c:a", kind: "carbon", display_name: "A" },
  } as LiveTicket, { drafts });
  try {
    await answered;
    return { left: (await drafts.list("a", "d_1")).length, offered: live.recoveredDraft?.text ?? null };
  } finally {
    live.destroy();
    Object.assign(globalThis, before);
  }
}

test("unsaved text waits on the device when only the sign-in is over", async () => {
  assert.deepEqual(await openWhile(401, "signed_out"), { left: 1, offered: null });
});

test("unsaved text is offered to copy, and not kept, when the doc isn't theirs to open any more", async () => {
  assert.deepEqual(await openWhile(403, "forbidden"), { left: 0, offered: "Typed offline" });
});
