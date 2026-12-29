"use client";

/**
 * One doc: the live editor in a calm reading column, with the top bar (where it is, its title, who's here, sharing),
 * the formatting bar for people who can write, the comments beside it, and versions, links and find on demand.
 * A PDF shown as it is opens in the PDF view instead. Signed-out readers of a public doc see it read only.
 */
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { flushSync } from "react-dom";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import type { Editor } from "@tiptap/react";
import "katex/dist/katex.min.css";
import { api, seg, upload } from "@/lib/client/api";
import { notify, notifyError } from "@/lib/notify";
import { type LiveDoc, type RecoveredDraft } from "@/lib/write/live";
import { consumeUnsavedDraftText } from "@/lib/write/offline-drafts";
import { acquireWorkspaceLive } from "@/lib/write/workspace-live";
import { useTing } from "@/lib/write/use-ting";
import { useWorkspaceTabs } from "@/components/workspace/workspace-tabs";
import { keys, useThreads } from "@/lib/write/queries";
import { atLeast, type Account, type Anchor, type Doc, type LiveTicket, type Thread } from "@/lib/write/types";
import { denyWorkspaceDoc } from "@/lib/write/workspace-docs";
import { ApiError } from "@/lib/errors";
import { DocEditor, type EditMode } from "@/components/editor/editor";
import { anchorFor } from "@/components/editor/anchors";
import { EmailGate } from "./email-gate";
import { TopBar } from "./top-bar";
import { Toolbar } from "./toolbar";
import { EditorMenu } from "./editor-menu";
import { CommentsPanel } from "./comments-panel";
import { FocusedComment } from "./focused-comment";
import { revealThreadAnchor } from "./thread-anchor";
import { SelectionComment, type PendingComment } from "./selection-comment";
import { FindBar } from "./find-bar";
import { VersionsPanel } from "./versions-panel";
import { LinksPanel } from "./links-panel";
import { PdfView } from "./pdf-view";
import { StatusBar } from "./status-bar";
import { DocHeading } from "./doc-heading";
import { ImageAreas } from "./image-areas";
import { SectionGutter } from "./section-gutter";
import { CommentMarkers } from "./comment-markers";
import { ContentLoading } from "./content-loading";
import { LostDraftRecovery } from "./lost-draft-recovery";
import styles from "./doc.module.css";

const formatFallback = new Map<string, boolean>();
const FORMAT_EVENT = "silicon-write:format-preference";
function subscribeFormat(listener: () => void) {
  window.addEventListener("storage", listener); window.addEventListener(FORMAT_EVENT, listener);
  return () => { window.removeEventListener("storage", listener); window.removeEventListener(FORMAT_EVENT, listener); };
}

export type Panel = "comments" | "versions" | "links" | null;

export interface DocPageProps {
  initialDoc: Doc;
  account: Account | null;
  initialLiveTicket?: LiveTicket | null;
}

export function DocPage({ initialDoc, account, initialLiveTicket }: DocPageProps) {
  const client = useQueryClient();
  const { registerDoc, consumeEditorFocus } = useWorkspaceTabs();
  const docId = initialDoc.id;
  const { data: doc = initialDoc } = useQuery({
    queryKey: keys.doc(docId),
    queryFn: () => api.get<Doc>(`/v1/docs/${seg(docId)}`),
    initialData: initialDoc,
  });
  useEffect(() => {
    registerDoc(doc);
  }, [doc, registerDoc]);
  const role = doc.role;
  const canEdit = atLeast(role, "editor") && !doc.deleted_at;
  const canComment = atLeast(role, "commenter") && Boolean(account);
  const [mode, setMode] = useState<EditMode>(canEdit ? "editing" : canComment ? "suggesting" : "viewing");
  const [live, setLive] = useState<LiveDoc | null>(null);
  const [reloadGen, setReloadGen] = useState(0);
  const [recovered, setRecovered] = useState<RecoveredDraft | null>(null);
  const liveView = useMemo<LiveDoc | null>(() => {
    if (!live) return null;
    void reloadGen;
    return {
      get ydoc() { return live.ydoc; },
      get provider() { return live.provider; },
      get authors() { return live.authors; },
      get role() { return live.role; },
      set role(value) { live.role = value; },
      get account() { return live.account; },
      set account(value) { live.account = value; },
      on: listener => live.on(listener),
      hasPendingChanges: () => live.hasPendingChanges(),
      get hasLoaded() { return live.hasLoaded; },
      get rejectionReason() { return live.rejectionReason; },
      get recoveredDraft() { return live.recoveredDraft; },
      clearRecoveredDraft: () => live.clearRecoveredDraft(),
      flush: () => live.flush(),
      destroy: () => live.destroy(),
    };
  }, [live, reloadGen]);
  const liveReady = useSyncExternalStore(useCallback(listener => {
    liveView?.provider.on("sync", listener);
    return () => { liveView?.provider.off("sync", listener); };
  }, [liveView]), () => liveView?.hasLoaded ?? false, () => false);
  const [liveError, setLiveError] = useState<string | null>(null);
  const [editor, setEditor] = useState<Editor | null>(null);
  // The thread to open first comes from a link (?thread=…).
  const wantedThread = useSearchParams().get("thread");
  const [panel, setPanel] = useState<Panel>(null);
  const [activeThread, setActiveThread] = useState<string | null>(wantedThread);
  const [focusedThreadId, setFocusedThreadId] = useState<string | null>(canComment ? wantedThread : null);
  const [focusedThreadSource, setFocusedThreadSource] = useState<"passage" | "marker">("passage");
  const [pending, setPending] = useState<PendingComment | null>(null);
  const [findOpen, setFindOpen] = useState(false);
  const formatKey = `silicon-write:format:${account?.uuid ?? "guest"}`;
  const formatOpen = useSyncExternalStore(subscribeFormat, () => {
    try { return localStorage.getItem(formatKey) !== "closed"; } catch { return formatFallback.get(formatKey) ?? true; }
  }, () => true);
  const setFormatOpen = useCallback((open: boolean) => {
    formatFallback.set(formatKey, open);
    try { localStorage.setItem(formatKey, open ? "open" : "closed"); } catch { /* Keep the in-memory preference. */ }
    window.dispatchEvent(new Event(FORMAT_EVENT));
  }, [formatKey]);
  const toggleFormat = () => setFormatOpen(!formatOpen);
  const [emailRequired, setEmailRequired] = useState(false);
  const [lostAccess, setLostAccess] = useState(false);
  const imageInput = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (doc.kind !== "doc" || !canEdit || lostAccess || liveError) {
      consumeEditorFocus(docId);
    } else if (editor && consumeEditorFocus(docId)) {
      // Focus synchronously: a deferred command could override the next click.
      editor.view.focus();
    }
  }, [docId, doc.kind, canEdit, lostAccess, liveError, editor, consumeEditorFocus]);

  const tingActive = useTing(docId, account?.uuid ?? null, !doc.deleted_at && !lostAccess && !emailRequired, canComment);
  const threadsQuery = useThreads(docId, "all", canComment, doc.kind === "pdf" ? (tingActive ? 30_000 : 2_000) : false);
  const allThreads = useMemo(() => threadsQuery.data?.threads ?? [], [threadsQuery.data]);
  const threads = useMemo(() => allThreads.filter(thread => thread.status === "open"), [allThreads]);
  const focusedThread = allThreads.find(thread => thread.id === focusedThreadId);
  const deepLinkShown = useRef<string | null>(null);

  // A link can point at a resolved conversation or a PDF page that is still loading.
  useEffect(() => {
    if (!wantedThread || deepLinkShown.current === wantedThread || !canComment) return;
    const thread = allThreads.find(item => item.id === wantedThread);
    if (!thread || doc.kind === "doc" && !editor) return;
    const reveal = () => {
      if (deepLinkShown.current === wantedThread) return;
      if (revealThreadAnchor(editor, thread) || thread.orphaned) deepLinkShown.current = wantedThread;
    };
    reveal();
    if (deepLinkShown.current === wantedThread) return;
    const observer = new MutationObserver(reveal);
    observer.observe(document.getElementById("main") ?? document.body, { childList: true, subtree: true });
    return () => observer.disconnect();
  }, [wantedThread, allThreads, canComment, doc.kind, editor]);

  // The live connection (docs only; a PDF has no live text).
  useEffect(() => {
    if (doc.kind !== "doc" || doc.deleted_at) return;
    let disposed = false;
    let current: Awaited<ReturnType<typeof acquireWorkspaceLive>> | null = null;
    acquireWorkspaceLive(docId, account?.uuid ?? null, initialLiveTicket)
      .then(next => {
        if (disposed) {
          next.release();
          return;
        }
        current = next;
        setLive(next);
        if (next.recoveredDraft) setRecovered(next.recoveredDraft);
        if (next.rejectionReason) {
          setLiveError(next.rejectionReason);
          setMode("viewing");
        }
      })
      .catch(error => {
        if (disposed) return;
        if (error instanceof ApiError && error.code === "email_required") { denyWorkspaceDoc(docId); setEmailRequired(true); }
        else if (error instanceof ApiError && [401, 403, 404].includes(error.status)) {
          denyWorkspaceDoc(docId);
          setLostAccess(true);
          if (account?.uuid && error.status !== 401) {
            void consumeUnsavedDraftText(account.uuid, docId).then(text => {
              if (!disposed && text) setRecovered({ reason: "You no longer have access to this document.", text });
            });
          }
        }
        setLiveError(error instanceof Error ? error.message : "The doc couldn't be opened.");
      });
    return () => {
      disposed = true;
      current?.release();
      setLive(null);
    };
  }, [docId, doc.kind, doc.deleted_at, account?.uuid, initialLiveTicket]);

  // What the service tells everyone with the doc open.
  useEffect(() => {
    if (!live) return;
    return live.on(event => {
      switch (event.type) {
        case "email_required":
          denyWorkspaceDoc(docId); setEmailRequired(true); break;
        case "threads":
          client.invalidateQueries({ queryKey: ["threads", docId] });
          client.invalidateQueries({ queryKey: keys.suggestions(docId) });
          break;
        case "meta":
          client.invalidateQueries({ queryKey: keys.doc(docId) });
          break;
        case "role":
          if (event.role === null) {
            if (live.recoveredDraft?.text) setRecovered(live.recoveredDraft);
            denyWorkspaceDoc(docId);
            setLostAccess(true);
          } else if (event.role === "viewer") {
            setMode("viewing");
          } else if (event.role === "commenter") {
            setMode(current => current === "editing" ? "suggesting" : current);
          }
          client.invalidateQueries({ queryKey: keys.doc(docId) });
          break;
        case "reloaded":
          setEditor(null);
          setLiveError(null);
          setReloadGen(n => n + 1);
          break;
        case "rejected": {
          notify.warning("That change wasn't saved", event.reason);
          const text = event.text ?? live.recoveredDraft?.text ?? "";
          setRecovered(prev => ({ reason: event.reason, text: text || prev?.text || "" }));
          if (live.rejectionReason) {
            setLiveError(event.reason);
            setMode("viewing");
          } else {
            setLiveError(null);
            if (live.role === "viewer") setMode("viewing");
            else if (live.role === "commenter") setMode(current => current === "editing" ? "suggesting" : current);
          }
          client.invalidateQueries({ queryKey: keys.doc(docId) });
          break;
        }
      }
    });
  }, [live, client, docId]);

  // Suggestions changed in the doc: refresh their list.
  useEffect(() => {
    if (!editor) return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const changed = () => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        client.invalidateQueries({ queryKey: keys.suggestions(docId) });
        client.invalidateQueries({ queryKey: ["threads", docId] });
      }, 600);
    };
    editor.on("update", changed);
    return () => {
      editor.off("update", changed);
      if (timer) clearTimeout(timer);
    };
  }, [editor, client, docId]);

  /** Starts a comment on what's selected: text, or the cell, image or section the cursor is in. */
  const startComment = useCallback(
    (options: { kind?: Anchor["kind"]; range?: { from: number; to: number } } = {}) => {
      if (!editor || !canComment) return;
      const kind = options.kind;
      const given = options.range ?? null;
      const { from, to, empty } = given ? { ...given, empty: given.to <= given.from } : editor.state.selection;
      const node = editor.state.doc.nodeAt(from);
      let anchor: PendingComment["anchor"] | null = null;
      if (!empty && node?.type.name === "image" && to - from === node.nodeSize) {
        const a = anchorFor(editor, from, from);
        if (a) anchor = { kind: "image", start: a.start, quote: node.attrs.alt || "Image" };
      } else if (!empty && kind !== "block") {
        const a = anchorFor(editor, from, to);
        const quote = editor.state.doc.textBetween(from, to, " ", "￼").slice(0, 2000);
        if (a) anchor = { kind: "text", start: a.start, end: a.end, quote };
      } else {
        const $from = editor.state.doc.resolve(from);
        let inCell: number | null = null;
        for (let depth = $from.depth; depth > 0; depth--) {
          const name = $from.node(depth).type.name;
          if (name === "tableCell" || name === "tableHeader") inCell = $from.start(depth);
        }
        if (inCell !== null && kind !== "block") {
          const a = anchorFor(editor, inCell, inCell);
          if (a) anchor = { kind: "cell", start: a.start, quote: $from.parent.textContent.slice(0, 200) };
        } else if ($from.depth > 0) {
          const start = $from.before(1);
          const a = anchorFor(editor, start + 1, start + 1);
          if (a) anchor = { kind: "block", start: a.start, quote: $from.node(1).textContent.slice(0, 200) };
        }
      }
      if (!anchor) return;
      const coords = editor.view.coordsAtPos(empty ? from : to);
      setPending({ anchor, top: coords.bottom, left: coords.left });
      setFocusedThreadId(null);
      setActiveThread(null);
      setPanel(null);
    },
    [editor, canComment],
  );

  // Keyboard: ⌘F find, ⌘⌥M comment.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const mod = event.metaKey || event.ctrlKey;
      if (mod && !event.altKey && event.key.toLowerCase() === "f" && doc.kind === "doc") {
        event.preventDefault();
        setFindOpen(true);
      }
      if (mod && event.altKey && (event.key.toLowerCase() === "m" || event.code === "KeyM") && canComment) {
        event.preventDefault();
        // Mount and focus the composer before the next typed character can reach the doc.
        flushSync(() => startComment());
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [startComment, canComment, doc.kind]);

  // The link shortcut can open its popover while the formatting bar is tucked away.
  // Reveal the bar in the same event so the popover still has a visible anchor.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "k"
        && editor?.view.hasFocus() && mode !== "viewing" && (canEdit || canComment && mode === "suggesting")) setFormatOpen(true);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [editor, mode, canEdit, canComment, setFormatOpen]);

  /** A comment on an area of an image. */
  const startImageAreaComment = useCallback(
    (imagePos: number, rect: { x: number; y: number; w: number; h: number } | undefined, at: { top: number; left: number }) => {
      if (!editor || !canComment) return;
      const a = anchorFor(editor, imagePos, imagePos);
      if (!a) return;
      const node = editor.state.doc.nodeAt(imagePos);
      setFocusedThreadId(null);
      setActiveThread(null);
      setPanel(null);
      setPending({ anchor: { kind: "image", start: a.start, ...(rect ? { rect } : {}), quote: node?.attrs.alt || "Image" }, top: at.top, left: at.left });
    },
    [editor, canComment],
  );

  /** A passage or avatar opens just that conversation, without moving the document. */
  const openThread = useCallback((id: string | null, source: "passage" | "marker" = "passage") => {
    setActiveThread(id);
    setFocusedThreadId(id);
    setFocusedThreadSource(source);
    setPending(null);
    setPanel(null);
  }, []);

  /** Navigation from the full list reveals the passage and keeps the list open. */
  const revealThread = useCallback((id: string | null) => {
    setActiveThread(id);
    const thread = allThreads.find(item => item.id === id);
    if (thread) revealThreadAnchor(editor, thread);
  }, [allThreads, editor]);

  const showPanel = useCallback((next: Panel) => {
    setFocusedThreadId(null);
    setPending(null);
    if (next !== "comments") setActiveThread(null);
    setPanel(next);
  }, []);

  const uploadImage = useCallback(
    async (file: File): Promise<string | null> => {
      const form = new FormData();
      form.append("file", file, file.name);
      try {
        const result = await upload<{ url: string }>(`/v1/docs/${seg(docId)}/assets`, form);
        return result.url;
      } catch (error) {
        notifyError(error, "The image couldn't be added");
        return null;
      }
    },
    [docId],
  );

  const pickImage = useCallback(() => imageInput.current?.click(), []);

  const onRefused = useCallback((reason: string) => notify.info("Not a suggestion", reason), []);

  if (emailRequired) return <EmailGate docId={docId} />;
  if (lostAccess) {
    return (
      <div className={styles.gone}>
        <h1>You no longer have access</h1>
        <p>The owner changed who can open this doc.</p>
        {recovered?.text ? (
          <div className={styles.saveWarning} role="alert">
            <p><strong>You had unsaved text for this doc.</strong> Copy it now — it won’t be kept in this browser.</p>
            <pre className={styles.recoveredText}>{recovered.text}</pre>
            <div className={styles.saveWarningActions}>
              <button type="button" onClick={() => void navigator.clipboard.writeText(recovered.text).then(() => notify.success("Unsaved text copied")).catch(error => notifyError(error, "The text couldn’t be copied"))}>
                Copy unsaved text
              </button>
            </div>
          </div>
        ) : (
          <LostDraftRecovery docId={docId} accountUuid={account?.uuid ?? null} reason="You no longer have access to this document." />
        )}
        <Link href="/library">Back to your docs</Link>
      </div>
    );
  }

  const writable = canEdit || (canComment && mode === "suggesting");
  const hasFormatting = writable && editor && doc.kind === "doc" && mode !== "viewing";
  const contentReady = doc.kind === "pdf" || Boolean(doc.deleted_at) || Boolean(liveReady && editor);

  return (
    <div className={styles.page} data-panel={panel ?? "none"} data-comments={threads.length ? "present" : undefined} data-formatting={formatOpen && hasFormatting ? "open" : "closed"}>
      <a href="#main" className={styles.skipLink}>Skip to content</a>
      <TopBar
        doc={doc}
        account={account}
        live={liveView}
        editor={editor}
        mode={mode}
        onMode={setMode}
        canEdit={canEdit}
        canComment={canComment}
        panel={panel}
        onPanel={showPanel}
        onFind={() => setFindOpen(true)}
        openThreads={threads.length}
        formatOpen={formatOpen}
        onFormat={toggleFormat}
        liveError={liveError}
      />
      {hasFormatting ? (
        <div id="doc-formatting" className={styles.formattingWrap} hidden={!formatOpen}>
          <Toolbar editor={editor} canEdit={canEdit} suggesting={mode === "suggesting" || !canEdit} onComment={canComment ? () => startComment() : undefined} onImage={pickImage} />
        </div>
      ) : null}
      <div className={styles.body}>
        <main id="main" className={styles.main} tabIndex={-1} aria-busy={!contentReady && !liveError}>
          <DocHeading doc={doc} canEdit={canEdit} />
          {recovered || liveView?.rejectionReason ? (
            <div className={styles.saveWarning} role="alert">
              <p><strong>That change wasn’t saved.</strong> {recovered?.reason ?? liveView?.rejectionReason}</p>
              {recovered?.text ? (
                <>
                  <p>The saved document was reloaded. Copy your unsaved text below if you still need it.</p>
                  <pre className={styles.recoveredText}>{recovered.text}</pre>
                  <div className={styles.saveWarningActions}>
                    <button type="button" onClick={() => void navigator.clipboard.writeText(recovered.text).then(() => notify.success("Unsaved text copied")).catch(error => notifyError(error, "The text couldn’t be copied"))}>
                      Copy unsaved text
                    </button>
                    <button type="button" onClick={() => { liveView?.clearRecoveredDraft(); setRecovered(null); }}>
                      Dismiss
                    </button>
                  </div>
                </>
              ) : (
                <>
                  <p>{liveView?.rejectionReason ? "Copy any unsaved text before reloading the saved version." : "The saved document was reloaded."}</p>
                  <div className={styles.saveWarningActions}>
                    {liveView?.rejectionReason && editor ? (
                      <button type="button" onClick={() => void navigator.clipboard.writeText(editor.getText()).then(() => notify.success("Unsaved text copied")).catch(error => notifyError(error, "The text couldn’t be copied"))}>
                        Copy unsaved text
                      </button>
                    ) : null}
                    {recovered ? <button type="button" onClick={() => { liveView?.clearRecoveredDraft(); setRecovered(null); }}>Dismiss</button> : null}
                  </div>
                </>
              )}
            </div>
          ) : null}
          {doc.deleted_at ? (
            <>
              <p className={styles.trashNotice}>This doc is in the trash. Restore it to edit it again.</p>
              <LostDraftRecovery docId={docId} accountUuid={account?.uuid ?? null} reason="This doc is in the trash and can’t be edited." />
            </>
          ) : null}
          {findOpen && editor ? <FindBar editor={editor} canReplace={canEdit && mode === "editing"} onClose={() => setFindOpen(false)} /> : null}
          {doc.kind === "doc" && !contentReady ? (
            liveError ? <div className={styles.loading} role="alert"><p className={styles.error}>{liveError}</p><button type="button" className={styles.textButton} onClick={() => window.location.reload()}>Try again</button></div> : <ContentLoading />
          ) : null}
          {doc.kind === "pdf" ? (
            <PdfView doc={doc} canComment={canComment} canEdit={canEdit} threads={threads} activeThread={activeThread} pending={pending?.anchor ?? null} onActivate={openThread} onCommentArea={(anchor, at) => { openThread(null); setPending({ anchor, ...at }); }} />
          ) : liveView && liveReady ? (
            <div className={styles.column} hidden={!contentReady}>
              <DocEditor
                key={reloadGen}
                live={liveView}
                docId={docId}
                account={account}
                canEdit={canEdit}
                canSuggest={canComment}
                mode={canEdit ? mode : canComment && mode === "suggesting" ? "suggesting" : "viewing"}
                threads={threads}
                activeThread={activeThread}
                onActivateThread={openThread}
                onRefused={onRefused}
                onReady={setEditor}
                onUploadImage={uploadImage}
                pickImage={pickImage}
              />
              {editor ? <EditorMenu editor={editor} docId={docId} live={liveView} canEdit={canEdit} canComment={canComment} writable={writable && mode !== "viewing"} onComment={() => startComment()} onReview={() => showPanel("comments")} /> : null}
              {editor ? <CommentMarkers editor={editor} threads={threads} activeThread={activeThread} onActivate={id => openThread(id, "marker")} /> : null}
              {editor && canComment ? <SectionGutter editor={editor} onComment={pos => startComment({ kind: "block", range: { from: pos, to: pos } })} /> : null}
              {editor ? <ImageAreas editor={editor} threads={threads} activeThread={activeThread} pending={pending?.anchor ?? null} canComment={canComment} onActivate={openThread} onCommentArea={startImageAreaComment} /> : null}
            </div>
          ) : null}
          {canComment && (editor || doc.kind === "pdf") ? (
            <SelectionComment
              editor={editor}
              docId={docId}
              account={account}
              pending={pending}
              onPending={setPending}
              onStart={range => startComment({ range })}
              onCreated={(thread, activate) => {
                client.setQueryData<{ threads: Thread[] }>(keys.threads(docId, "all"), current => ({ threads: [...(current?.threads ?? []).filter(item => item.id !== thread.id), thread] }));
                client.invalidateQueries({ queryKey: ["threads", docId] });
                if (activate) openThread(thread.id);
              }}
            />
          ) : null}
        </main>
        {panel === "comments" && canComment ? (
          <CommentsPanel docId={docId} doc={doc} account={account!} threads={allThreads} activeThread={activeThread} onActivate={revealThread} editor={editor} canEdit={canEdit} live={liveView} onClose={() => showPanel(null)} />
        ) : null}
        {panel === "versions" && canEdit ? <VersionsPanel doc={doc} editor={editor} live={liveView} onClose={() => showPanel(null)} /> : null}
        {panel === "links" && account ? <LinksPanel doc={doc} onClose={() => showPanel(null)} /> : null}
      </div>
      {focusedThread && canComment ? <FocusedComment key={`${focusedThread.id}:${focusedThreadSource}`} docId={docId} thread={focusedThread} anchorSource={focusedThreadSource} account={account!} editor={editor} onClose={() => openThread(null)} onAll={() => showPanel("comments")} /> : null}
      {editor && doc.kind === "doc" ? <StatusBar editor={editor} /> : null}
      <input
        ref={imageInput}
        type="file"
        accept="image/*"
        hidden
        onChange={async event => {
          const file = event.target.files?.[0];
          event.target.value = "";
          if (!file || !editor) return;
          const url = await uploadImage(file);
          if (url) editor.chain().focus().setImage({ src: url, alt: file.name.replace(/\.[^.]+$/, "") }).run();
        }}
      />
    </div>
  );
}

export type { Thread };
