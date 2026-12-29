"use client";

/**
 * The live connection to a doc: a Yjs document kept in sync with the service over y-websocket.
 *
 * - The initial page prepares a ticket on the server. Workspace opens and reconnects ask this site for a ticket
 *   (`POST /api/v1/docs/{id}/live`, signed in or, for a public doc, not); the
 *   ticket names the doc, the account and its role, and is good for ten minutes. A fresh one is fetched before it runs
 *   out and before every reconnect, so reconnecting always carries a valid ticket.
 * - Unsaved local edits are kept in IndexedDB per account and document until a server checkpoint confirms them, and
 *   replayed cleanly on reopen or reconnect. After a refused change (or lost write access), the refused drafts are
 *   cleared, the clean document is loaded anew, and the typed text is offered to copy.
 * - When the connection drops, this file reconnects, not y-websocket: after a short random pause that grows with every
 *   failure, because a restarting service drops everyone at once. What the service doesn't have yet is sent then.
 * - Besides the Yjs sync (message 0) and awareness (1), the service sends JSON events as message 100: who each Yjs
 *   client belongs to (`authors`), that threads, the doc's details or the caller's role changed, or that an edit was
 *   refused.
 */
import { WebsocketProvider } from "y-websocket";
import * as Y from "yjs";
import * as decoding from "lib0/decoding";
import * as encoding from "lib0/encoding";
import * as syncProtocol from "y-protocols/sync";
import { api, seg } from "@/lib/client/api";
import type { Account, LiveTicket, Role } from "./types";
import { reconnectPause } from "./reconnect";
import { SyncCheckpoint } from "./sync-checkpoint";
import {
  DRAFT_MAX_AGE_MS,
  extractTextFromUpdates,
  extractUnsavedText,
  hasUnsavedChangesBeyond,
  offlineDrafts,
  type DraftRecord,
  type DraftStore,
} from "./offline-drafts";

export const MESSAGE_EVENT = 100;

export interface RecoveredDraft {
  reason: string;
  text: string;
}

export type LiveEvent =
  | { type: "saved" }
  | { type: "email_required" }
  | { type: "authors"; clients: Record<string, Account> }
  | { type: "threads" }
  | { type: "meta" }
  | { type: "role"; role: Role | null }
  | { type: "rejected"; reason: string; text?: string }
  | { type: "reloaded" }
  | { type: "hello"; role: Role; account: Account | null; seq: number };

export interface LiveDoc {
  readonly ydoc: Y.Doc;
  readonly provider: WebsocketProvider;
  /** Yjs client id → the account it belongs to. */
  authors: Map<number, Account>;
  role: Role;
  account: Account | null;
  on(listener: (event: LiveEvent) => void): () => void;
  /** True until a server round trip has acknowledged all earlier local updates. */
  hasPendingChanges(): boolean;
  readonly hasLoaded: boolean;
  readonly rejectionReason: string | null;
  readonly recoveredDraft: RecoveredDraft | null;
  clearRecoveredDraft(): void;
  flush(): Promise<boolean>;
  destroy(): void;
}

export interface ConnectLiveOptions {
  drafts?: DraftStore;
}

const TICKET_REFRESH_MS = 5 * 60_000;
/** A connection that lasted this long was a good one: the next pause is a short one again. */
const LASTED_MS = 10_000;
const RELOAD_WAIT_MS = 5_000;
const MISSING_CHANGE = "An earlier change is missing. Reconnect to sync your changes first.";
const LOST_WRITE_REASON = "You no longer have permission to edit this document.";
const LOST_ACCESS_REASON = "You no longer have access to this document.";
const DRAFT_REPLAY_ORIGIN = Symbol("offline-draft-replay");

function newSessionId(): string {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function isPermissionRefusal(reason: string): boolean {
  const lower = reason.toLowerCase();
  return lower.includes("permission") || lower.includes("can't change") || lower.includes("read only") || lower.includes("sign in to change");
}

function errorStatus(error: unknown): number | null {
  if (error && typeof error === "object" && "status" in error && typeof error.status === "number") return error.status;
  return null;
}

function errorCode(error: unknown): string | null {
  if (error && typeof error === "object" && "code" in error && typeof error.code === "string") return error.code;
  return null;
}

async function fetchTicket(docId: string): Promise<LiveTicket> {
  return api.post<LiveTicket>(`/v1/docs/${seg(docId)}/live`);
}

interface Session {
  readonly sessionId: string;
  readonly ydoc: Y.Doc;
  readonly provider: WebsocketProvider;
  readonly checkpoint: SyncCheckpoint;
  readonly lastServerSV: Map<number, number>;
  readonly restoredIds: Set<number>;
  readonly appliedDraftIds: Set<number>;
  hasLoaded: boolean;
  lostAccess: boolean;
  readonly loadedPromise: Promise<void>;
  hasDirtyState(): boolean;
  connect(): void;
  stopReconnect(): void;
  updateTicket(ticket: string): void;
  destroy(): void;
}

export async function connectLive(docId: string, initialTicket?: LiveTicket | null, options?: ConnectLiveOptions): Promise<LiveDoc> {
  const drafts = options?.drafts ?? offlineDrafts;
  // The initial page prepares access on the server, alongside its metadata request.
  // A delayed/historical navigation can carry an expired ticket; fetch a new one then.
  let currentTicket = initialTicket && Date.parse(initialTicket.expires_at) > Date.now() + 30_000
    ? initialTicket : await fetchTicket(docId);
  let accountUuid: string | null = currentTicket.account?.uuid ?? null;
  let preloadedDrafts: DraftRecord[] | null = accountUuid ? await drafts.list(accountUuid, docId).catch(() => []) : [];

  const listeners = new Set<(event: LiveEvent) => void>();
  const authors = new Map<number, Account>();
  let destroyed = false;
  let reloading = false;
  let recoveredDraft: RecoveredDraft | null = null;
  let persistQueue: Promise<void> = Promise.resolve();
  let active!: Session;

  const emit = (event: LiveEvent) => {
    for (const listener of listeners) listener(event);
  };

  const enqueuePersist = (task: () => Promise<void>): Promise<void> => {
    const next = persistQueue.then(task, task).catch(() => undefined);
    persistQueue = next;
    return next;
  };

  const live: LiveDoc = {
    get ydoc() { return active.ydoc; },
    get provider() { return active.provider; },
    authors,
    role: currentTicket.role,
    account: currentTicket.account,
    on(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    hasPendingChanges: () => active.checkpoint.hasChanges,
    get hasLoaded() { return active.hasLoaded; },
    get rejectionReason() { return active.checkpoint.rejectionReason; },
    get recoveredDraft() { return recoveredDraft; },
    clearRecoveredDraft() { recoveredDraft = null; },
    flush: () => (destroyed || reloading) ? Promise.resolve(false) : active.checkpoint.flush(),
    destroy() {
      if (destroyed) return;
      destroyed = true;
      clearInterval(refresher);
      active.destroy();
      listeners.clear();
    },
  };

  const handleLostAccess = (reason = LOST_ACCESS_REASON) => {
    const session = active;
    session.stopReconnect();
    const text = extractUnsavedText(session.ydoc, session.lastServerSV);
    if (text) recoveredDraft = { reason, text };
    const scopedAccount = accountUuid;
    if (scopedAccount) {
      void enqueuePersist(async () => {
        const remaining = await drafts.list(scopedAccount, docId).catch(() => []);
        await drafts.removeDoc(scopedAccount, docId).catch(() => undefined);
        if (!recoveredDraft?.text && remaining.length) {
          const now = Date.now();
          const liveUpdates = remaining.filter(r => now - r.createdAt <= DRAFT_MAX_AGE_MS).map(r => r.update);
          const extra = extractTextFromUpdates(liveUpdates);
          if (extra) {
            recoveredDraft = { reason, text: extra };
            emit({ type: "rejected", reason, text: extra });
          }
        }
      });
    }
    emit({ type: "role", role: null });
  };

  const refreshTicket = async (): Promise<"ok" | "email_required" | "signed_out" | "lost_access" | "error"> => {
    try {
      const next = await fetchTicket(docId);
      currentTicket = next;
      live.role = next.role;
      live.account = next.account;
      if (next.account?.uuid) accountUuid = next.account.uuid;
      active.updateTicket(next.ticket);
      return "ok";
    } catch (error) {
      if (errorCode(error) === "email_required") {
        emit({ type: "email_required" });
        return "email_required";
      }
      const status = errorStatus(error);
      // The sign-in is over, the right to the document isn't: the drafts wait until the same person is back.
      if (status === 401) return "signed_out";
      if (status === 403 || status === 404) {
        return "lost_access";
      }
      return "error";
    }
  };

  const recoverFromRefusal = async (
    reason: string,
    opts?: { precomputedText?: string; clearAllDocDrafts?: boolean },
  ) => {
    if (destroyed || reloading) return;
    const old = active;
    if (!opts?.precomputedText && !old.hasDirtyState()) {
      old.checkpoint.reject(reason);
      emit({ type: "rejected", reason });
      return;
    }
    reloading = true;
    old.checkpoint.reject(reason);
    old.stopReconnect();
    old.provider.disconnect();

    const scopedAccount = accountUuid;
    const clearAll = Boolean(opts?.clearAllDocDrafts) || isPermissionRefusal(reason);
    const oldAppliedIds = [...old.appliedDraftIds];
    const oldSessionId = old.sessionId;
    if (scopedAccount) {
      await enqueuePersist(async () => {
        if (clearAll) {
          await drafts.removeDoc(scopedAccount, docId);
        } else {
          await drafts.removeSessionUpTo(scopedAccount, docId, oldSessionId, Number.MAX_SAFE_INTEGER);
          if (oldAppliedIds.length) await drafts.removeIds(oldAppliedIds);
        }
      });
    }
    if (destroyed) {
      old.destroy();
      return;
    }

    const refreshed = await refreshTicket();
    if (destroyed) {
      old.destroy();
      return;
    }
    if (refreshed === "email_required") {
      old.destroy();
      reloading = false;
      return;
    }
    if (refreshed === "lost_access") {
      const extracted = extractUnsavedText(old.ydoc, old.lastServerSV);
      const text = opts?.precomputedText && opts.precomputedText.length >= extracted.length ? opts.precomputedText : extracted;
      if (scopedAccount && !clearAll) await enqueuePersist(() => drafts.removeDoc(scopedAccount, docId));
      old.destroy();
      recoveredDraft = { reason, text };
      reloading = false;
      emit({ type: "rejected", reason, text });
      emit({ type: "role", role: null });
      return;
    }
    if (live.role === "viewer" && scopedAccount && !clearAll) {
      await enqueuePersist(() => drafts.removeDoc(scopedAccount, docId));
    }

    // Load a clean copy of the document from the server without replaying the refused draft.
    const fresh = createSession(false);
    fresh.connect();
    await Promise.race([
      fresh.loadedPromise,
      new Promise<void>(resolve => setTimeout(resolve, RELOAD_WAIT_MS)),
    ]);
    if (destroyed) {
      fresh.destroy();
      old.destroy();
      return;
    }

    const extracted = extractUnsavedText(old.ydoc, old.lastServerSV);
    const text = opts?.precomputedText && opts.precomputedText.length >= extracted.length ? opts.precomputedText : extracted;
    active = fresh;
    old.destroy();
    recoveredDraft = { reason, text };
    reloading = false;
    if (fresh.lostAccess) {
      if (scopedAccount && !clearAll) await enqueuePersist(() => drafts.removeDoc(scopedAccount, docId));
      emit({ type: "rejected", reason, text });
      emit({ type: "role", role: null });
      return;
    }
    emit({ type: "reloaded" });
    emit({ type: "rejected", reason, text });
  };

  function createSession(applyDraftsInitially: boolean): Session {
    const sessionId = newSessionId();
    const ydoc = new Y.Doc();
    // The ticket's URL is {server}/v1/live/{doc}; y-websocket adds "/{room}" itself.
    const serverUrl = currentTicket.url.slice(0, currentTicket.url.lastIndexOf("/"));
    const provider = new WebsocketProvider(serverUrl, docId, ydoc, {
      params: { ticket: currentTicket.ticket },
      disableBc: true,
      connect: false,
    });
    const lastServerSV = new Map<number, number>();
    const restoredIds = new Set<number>();
    const appliedDraftIds = new Set<number>();
    let restoredAtRev = 0;
    let sentSv: Map<number, number> | null = null;
    let checkpointTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let failures = 0;
    let syncedAt = 0;
    let sessionDestroyed = false;
    let allowReconnect = true;
    let handshakeComplete = false;
    let handshakeRunning = false;
    let skipDraftsOnce = !applyDraftsInitially;
    let serverState: Uint8Array | null = null;
    let recoveryAttempted = false;
    let resolveLoaded!: () => void;
    const loadedPromise = new Promise<void>(resolve => { resolveLoaded = resolve; });

    const isCurrent = () => !destroyed && !sessionDestroyed && active === session;

    const checkpoint = new SyncCheckpoint({
      ready: () => !destroyed && !sessionDestroyed && handshakeComplete && Boolean(provider.ws && provider.wsconnected && provider.synced),
      send: () => {
        // The server awaits each update before processing the next message on this socket.
        // Its SyncStep2 reply is a barrier for earlier edits, unlike `provider.synced`.
        sentSv = Y.decodeStateVector(Y.encodeStateVector(ydoc));
        const encoder = encoding.createEncoder();
        encoding.writeVarUint(encoder, 0);
        syncProtocol.writeSyncStep1(encoder, ydoc);
        provider.ws!.send(encoding.toUint8Array(encoder));
      },
      onAck: ackedRev => {
        if (sentSv) {
          for (const [client, clock] of sentSv) lastServerSV.set(client, Math.max(lastServerSV.get(client) ?? 0, clock));
          sentSv = null;
        }
        const scopedAccount = accountUuid;
        if (scopedAccount) {
          const confirmedRestored = ackedRev >= restoredAtRev && restoredIds.size > 0 ? [...restoredIds] : [];
          for (const id of confirmedRestored) restoredIds.delete(id);
          void enqueuePersist(async () => {
            await drafts.removeSessionUpTo(scopedAccount, docId, sessionId, ackedRev);
            if (confirmedRestored.length) await drafts.removeIds(confirmedRestored);
          });
        }
      },
      onSaved: () => {
        recoveryAttempted = false;
        if (isCurrent()) emit({ type: "saved" });
      },
    });

    const scheduleCheckpoint = () => {
      if (sessionDestroyed || destroyed) return;
      if (checkpointTimer) clearTimeout(checkpointTimer);
      checkpointTimer = setTimeout(() => { checkpointTimer = null; void checkpoint.flush(); }, 350);
    };

    const markLoaded = () => {
      if (!session.hasLoaded) {
        session.hasLoaded = true;
        resolveLoaded();
        // Notify React subscribers (useSyncExternalStore on provider "sync") once drafts are applied.
        if (provider.synced) provider.emit("sync", [true]);
      }
    };

    const session: Session = {
      sessionId,
      ydoc,
      provider,
      checkpoint,
      lastServerSV,
      restoredIds,
      appliedDraftIds,
      hasLoaded: false,
      lostAccess: false,
      loadedPromise,
      hasDirtyState: () => checkpoint.hasChanges || restoredIds.size > 0 || appliedDraftIds.size > 0,
      connect: () => {
        // The first state of a page has number 0, and Yjs ignores that from someone it doesn't know yet. Nobody would
        // see this person before the page renews its state by itself, after 15 seconds.
        provider.awareness.setLocalState(provider.awareness.getLocalState());
        provider.connect();
      },
      stopReconnect: () => {
        allowReconnect = false;
        provider.shouldConnect = false;
        if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
      },
      updateTicket: (ticket: string) => {
        provider.params = { ticket };
      },
      destroy: () => {
        if (sessionDestroyed) return;
        sessionDestroyed = true;
        allowReconnect = false;
        if (checkpointTimer) { clearTimeout(checkpointTimer); checkpointTimer = null; }
        if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
        checkpoint.disconnect();
        provider.destroy();
        ydoc.destroy();
      },
    };

    // y-websocket normally sends keystrokes as soon as the socket opens. On reconnect,
    // those can overtake the handshake that supplies their missing offline predecessors.
    // Keep them in the same Y.Doc until both halves of the handshake have arrived.
    const sendUpdate = provider._updateHandler;
    ydoc.off("update", sendUpdate);
    provider._updateHandler = (update, origin) => {
      if (handshakeComplete && !checkpoint.rejectionReason && origin !== DRAFT_REPLAY_ORIGIN) sendUpdate(update, origin);
    };
    ydoc.on("update", provider._updateHandler);

    const completeHandshakeWithRows = (ws: WebSocket, svBytes: Uint8Array, svMap: Map<number, number>, rows: DraftRecord[]) => {
      if (destroyed || sessionDestroyed || handshakeComplete || provider.ws !== ws || !provider.wsconnected || checkpoint.rejectionReason) return;
      const now = Date.now();
      const expiredIds: number[] = [];
      const foreignRows: DraftRecord[] = [];
      for (const row of rows) {
        if (row.id !== undefined && now - row.createdAt > DRAFT_MAX_AGE_MS) {
          expiredIds.push(row.id);
        } else if (row.sessionId !== sessionId && (row.id === undefined || !appliedDraftIds.has(row.id))) {
          foreignRows.push(row);
        }
      }
      if (expiredIds.length && accountUuid) {
        void enqueuePersist(() => drafts.removeIds(expiredIds));
      }

      if (live.role === "viewer") {
        const hasLocalUnsaved = checkpoint.hasChanges;
        if (hasLocalUnsaved || foreignRows.length > 0) {
          const scratch = new Y.Doc();
          Y.applyUpdate(scratch, Y.encodeStateAsUpdate(ydoc));
          for (const row of foreignRows) {
            try { Y.applyUpdate(scratch, row.update); } catch { /* ignore unreadable draft */ }
          }
          const unsavedText = extractUnsavedText(scratch, svMap);
          const hasDiff = hasLocalUnsaved || hasUnsavedChangesBeyond(scratch, ydoc);
          scratch.destroy();

          const scopedAccount = accountUuid;
          if (scopedAccount) {
            if (hasLocalUnsaved) {
              void enqueuePersist(() => drafts.removeDoc(scopedAccount, docId));
            } else {
              const ids = foreignRows.map(r => r.id).filter((id): id is number => id !== undefined);
              if (ids.length) void enqueuePersist(() => drafts.removeIds(ids));
            }
          }

          if (hasLocalUnsaved) {
            void recoverFromRefusal(LOST_WRITE_REASON, { precomputedText: unsavedText, clearAllDocDrafts: true });
            return;
          }
          if (hasDiff || unsavedText) {
            recoveredDraft = { reason: LOST_WRITE_REASON, text: unsavedText };
            if (isCurrent()) emit({ type: "rejected", reason: LOST_WRITE_REASON, text: unsavedText });
          }
        }
        handshakeComplete = true;
        markLoaded();
        return;
      }

      if (foreignRows.length > 0) {
        ydoc.transact(() => {
          for (const row of foreignRows) {
            try { Y.applyUpdate(ydoc, row.update, DRAFT_REPLAY_ORIGIN); } catch { /* ignore unreadable draft */ }
            if (row.id !== undefined) {
              appliedDraftIds.add(row.id);
              restoredIds.add(row.id);
            }
          }
        }, DRAFT_REPLAY_ORIGIN);
        restoredAtRev = checkpoint.changed();
      }

      const encoder = encoding.createEncoder();
      encoding.writeVarUint(encoder, 0);
      // Include edits typed between the two handshake messages as well as offline/restored edits.
      // The subsequent checkpoint must follow this catch-up on the same socket.
      syncProtocol.writeSyncStep2(encoder, ydoc, svBytes);
      ws.send(encoding.toUint8Array(encoder));
      handshakeComplete = true;
      markLoaded();
      if (checkpoint.hasChanges) scheduleCheckpoint();
    };

    const finishHandshake = () => {
      if (destroyed || sessionDestroyed || handshakeComplete || handshakeRunning || !serverState || !provider.synced || !provider.wsconnected || checkpoint.rejectionReason) return;
      const ws = provider.ws!;
      const svBytes = serverState;
      const svMap = Y.decodeStateVector(svBytes);
      for (const [client, clock] of svMap) lastServerSV.set(client, Math.max(lastServerSV.get(client) ?? 0, clock));

      if (skipDraftsOnce) {
        skipDraftsOnce = false;
        const encoder = encoding.createEncoder();
        encoding.writeVarUint(encoder, 0);
        syncProtocol.writeSyncStep2(encoder, ydoc, svBytes);
        ws.send(encoding.toUint8Array(encoder));
        handshakeComplete = true;
        markLoaded();
        if (checkpoint.hasChanges) scheduleCheckpoint();
        return;
      }

      if (preloadedDrafts !== null) {
        const rows = preloadedDrafts;
        preloadedDrafts = null;
        completeHandshakeWithRows(ws, svBytes, svMap, rows);
        return;
      }

      if (!accountUuid) {
        completeHandshakeWithRows(ws, svBytes, svMap, []);
        return;
      }

      handshakeRunning = true;
      const scopedAccount = accountUuid;
      void drafts.list(scopedAccount, docId).catch(() => [] as DraftRecord[]).then(rows => {
        handshakeRunning = false;
        completeHandshakeWithRows(ws, svBytes, svMap, rows);
      });
    };

    const handleSync = provider.messageHandlers[0];
    provider.messageHandlers[0] = (encoder, decoder, source, emitSynced, messageType) => {
      const subtype = decoding.peekVarUint(decoder);
      const isReply = subtype === syncProtocol.messageYjsSyncStep2;
      if (subtype === syncProtocol.messageYjsSyncStep1) {
        const copy = decoding.clone(decoder);
        decoding.readVarUint(copy);
        serverState = decoding.readVarUint8Array(copy);
      }
      const respondingTo = checkpoint.responseToken;
      handleSync(encoder, decoder, source, emitSynced, messageType);
      // Wait until y-websocket has sent the response built by handleSync.
      if (!handshakeComplete) queueMicrotask(finishHandshake);
      // Handling the initial reply emits sync, which can itself request a checkpoint.
      // That new request must wait for its own reply, never consume this one.
      if (isReply && checkpoint.reply(respondingTo) && checkpoint.hasChanges && !destroyed && !sessionDestroyed) scheduleCheckpoint();
    };

    ydoc.on("afterTransaction", tr => {
      if (tr.origin !== provider) return;
      for (const [client, clock] of tr.afterState) {
        if (clock > (tr.beforeState.get(client) ?? 0)) {
          lastServerSV.set(client, Math.max(lastServerSV.get(client) ?? 0, clock));
        }
      }
    });

    ydoc.on("update", (update, origin) => {
      if (origin === provider || origin === DRAFT_REPLAY_ORIGIN) return;
      if (checkpoint.rejectionReason || destroyed || sessionDestroyed) return;
      const rev = checkpoint.changed();
      const scopedAccount = accountUuid;
      if (scopedAccount) {
        const copy = new Uint8Array(update);
        void enqueuePersist(() => drafts.put({
          account: scopedAccount,
          docId,
          sessionId,
          rev,
          update: copy,
          createdAt: Date.now(),
        }).then(() => undefined));
      }
      scheduleCheckpoint();
    });

    provider.on("sync", (synced: boolean) => {
      if (synced) syncedAt = Date.now();
      if (synced && !handshakeComplete) queueMicrotask(finishHandshake);
      if (synced && handshakeComplete && checkpoint.hasChanges) scheduleCheckpoint();
    });

    provider.messageHandlers[MESSAGE_EVENT] = (_encoder, decoder) => {
      let event: LiveEvent;
      try {
        event = JSON.parse(new TextDecoder().decode(decoding.readVarUint8Array(decoder))) as LiveEvent;
      } catch {
        return;
      }
      if (event.type === "authors") {
        authors.clear();
        for (const [client, account] of Object.entries(event.clients)) authors.set(Number(client), account);
      }
      if (event.type === "hello") {
        live.role = event.role;
        live.account = event.account;
        if (event.account?.uuid) accountUuid = event.account.uuid;
      }
      if (event.type === "role") {
        if (event.role === null) {
          session.lostAccess = true;
          session.stopReconnect();
          resolveLoaded();
          if (isCurrent()) handleLostAccess();
          return;
        }
        live.role = event.role;
        if (event.role === "viewer" && isCurrent() && session.hasDirtyState()) {
          void recoverFromRefusal(LOST_WRITE_REASON, { clearAllDocDrafts: true });
        }
      }
      if (event.type === "rejected") {
        if (event.reason === MISSING_CHANGE && !recoveryAttempted && !checkpoint.rejectionReason && !reloading) {
          recoveryAttempted = true;
          checkpoint.changed();
          // Reconcile the existing Y.Doc by reconnecting; never reload away the local text or selection.
          // A second refusal before a confirmed save reloads the clean doc and offers the typed text to copy.
          provider.disconnect();
          return;
        }
        if (isCurrent()) {
          void recoverFromRefusal(event.reason);
        }
        return;
      }
      if (isCurrent()) emit(event);
    };

    const reconnect = async () => {
      reconnectTimer = null;
      if (destroyed || sessionDestroyed || !allowReconnect) return;
      const result = await refreshTicket();
      if (destroyed || sessionDestroyed || !allowReconnect) return;
      if (result === "email_required" || result === "signed_out") return;
      if (result === "lost_access") {
        if (isCurrent()) handleLostAccess();
        return;
      }
      // Cursors go away with the connection, but Yjs still knows how new each was and would ignore the same one from
      // the new connection. Forget the others', and make this one's new, so that everyone sees everyone again at once.
      const { awareness } = provider;
      for (const client of [...awareness.meta.keys()]) if (client !== awareness.clientID) awareness.meta.delete(client);
      awareness.setLocalState(awareness.getLocalState());
      provider.connect();
    };

    provider.on("connection-close", (event: CloseEvent | null) => {
      handshakeComplete = false;
      handshakeRunning = false;
      serverState = null;
      sentSv = null;
      checkpoint.disconnect();
      // y-websocket would try again by itself, with the old ticket and everyone at the same moment.
      provider.shouldConnect = false;
      // The service closes with 4400 to 4499 when trying again is no use (4403: no access any more).
      if (destroyed || sessionDestroyed || !allowReconnect || reconnectTimer || (event && event.code >= 4400 && event.code < 4500)) return;
      if (syncedAt && Date.now() - syncedAt > LASTED_MS) failures = 0;
      syncedAt = 0;
      reconnectTimer = setTimeout(() => void reconnect(), reconnectPause(failures++));
    });

    return session;
  }

  const refresher = setInterval(() => {
    void refreshTicket().then(result => {
      if (result === "lost_access" && !destroyed && !reloading) handleLostAccess();
    });
  }, TICKET_REFRESH_MS);

  active = createSession(true);
  active.connect();
  return live;
}
