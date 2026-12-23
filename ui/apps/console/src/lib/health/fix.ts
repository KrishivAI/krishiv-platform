// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
/** The server's advice in pieces: what stands between backticks is a command or a setting. An odd backtick is text. */
export function fixPieces(fix: string): { text: string; code: boolean }[] {
  const parts = fix.split("`");
  if (parts.length % 2 === 0) return [{ text: fix, code: false }];
  return parts.map((text, i) => ({ text, code: i % 2 === 1 })).filter((p) => p.text !== "");
}
