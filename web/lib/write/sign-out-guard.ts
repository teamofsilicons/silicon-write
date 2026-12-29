"use client";

/**
 * Bridge between `useSignOut()` and the workspace's confirmation dialog when unsaved edits exist in this browser.
 * Falls back to `window.confirm` if no dialog is mounted.
 */
type ConfirmHandler = () => Promise<boolean>;

const MESSAGE = "You have unsaved changes in this browser that haven't been saved yet. Signing out will permanently delete them. Sign out anyway?";

let handler: ConfirmHandler | null = null;

export function connectSignOutConfirm(next: ConfirmHandler): () => void {
  handler = next;
  return () => {
    if (handler === next) handler = null;
  };
}

export async function confirmUnsavedSignOut(): Promise<boolean> {
  if (handler) return handler();
  if (typeof window === "undefined") return true;
  return window.confirm(MESSAGE);
}
