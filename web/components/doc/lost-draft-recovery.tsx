"use client";

import { useEffect, useState } from "react";
import { usePathname } from "next/navigation";
import { notify, notifyError } from "@/lib/notify";
import { consumeUnsavedDraftText } from "@/lib/write/offline-drafts";
import styles from "./doc.module.css";

/**
 * Checks IndexedDB once for unsaved edits belonging to `(accountUuid, docId)` when a doc can no longer be opened or
 * edited, offers the typed text to copy, and deletes the stored draft so it is not kept forever.
 */
export function LostDraftRecovery({
  docId,
  accountUuid,
  reason = "You no longer have permission to edit this document.",
}: {
  docId?: string | null;
  accountUuid: string | null;
  reason?: string;
}) {
  const pathname = usePathname();
  const resolvedDocId = docId ?? (/^\/d\/(d_[A-Za-z0-9]+)$/.exec(pathname)?.[1] ?? null);
  const [text, setText] = useState("");
  const [dismissed, setDismissed] = useState(false);

  useEffect(() => {
    if (!accountUuid || !resolvedDocId) return;
    let active = true;
    void consumeUnsavedDraftText(accountUuid, resolvedDocId).then(found => {
      if (active && found) setText(found);
    });
    return () => { active = false; };
  }, [accountUuid, resolvedDocId]);

  if (!text || dismissed) return null;

  return (
    <div className={styles.saveWarning} role="alert">
      <p><strong>You had unsaved text for this doc.</strong> {reason} Copy it now — it won’t be kept in this browser.</p>
      <pre className={styles.recoveredText}>{text}</pre>
      <div className={styles.saveWarningActions}>
        <button
          type="button"
          onClick={() => void navigator.clipboard.writeText(text).then(() => notify.success("Unsaved text copied")).catch(error => notifyError(error, "The text couldn’t be copied"))}
        >
          Copy unsaved text
        </button>
        <button type="button" onClick={() => setDismissed(true)}>Dismiss</button>
      </div>
    </div>
  );
}
