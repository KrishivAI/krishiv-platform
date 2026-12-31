// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Signing out in one tab ends the session of every tab of this browser. The others are told, so none keeps showing
// pages from its memory after the person signed out. Without BroadcastChannel a tab learns it from its next call's `401`.

const CHANNEL = "krishiv.session";
/** This page load, so a tab does not take its own message for another tab's. */
const TAB = String(Math.random());
const channel = () => (typeof BroadcastChannel === "undefined" ? undefined : new BroadcastChannel(CHANNEL));

/** Tells this browser's other tabs that the session ended. It carries nothing about whose it was. */
export function tellSessionEnded(): void {
  const c = channel();
  c?.postMessage({ ended: TAB });
  c?.close();
}

/** Calls `ended` when another tab signed out; returns what stops listening. */
export function onSessionEnded(ended: () => void): () => void {
  const c = channel();
  if (c)
    c.onmessage = ({ data }: MessageEvent<{ ended?: string } | null>) => {
      if (data?.ended !== undefined && data.ended !== TAB) ended();
    };
  return () => c?.close();
}
