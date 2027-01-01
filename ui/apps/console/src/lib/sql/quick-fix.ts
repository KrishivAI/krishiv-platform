// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The one correction a failed run offers by itself: a division by zero becomes `try_divide(a, b)`, which gives an empty
// value where the divisor is zero and the same value everywhere else. Only for the exact division the engine names, and
// only when it can be read without doubt; anything else is left to the person.
import type { Statement } from "./model.ts";

/** Where the engine's error is in `text`, in UTF-16 units (`to` not included): null without a place of its own. */
export function errorSpan(s: Pick<Statement, "error"> | undefined, text: string): { from: number; to: number } | null {
  const at = s?.error?.position;
  if (at?.start == null || at.stop == null || at.start < 0 || at.stop < at.start) return null;
  const bytes = new TextEncoder().encode(text);
  if (at.stop >= bytes.length) return null;
  const read = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  try {
    const from = read.decode(bytes.subarray(0, at.start)).length;
    return { from, to: from + read.decode(bytes.subarray(at.start, at.stop + 1)).length };
  } catch {
    return null; // Inside a character: not a place in this text.
  }
}

const CLOSES: Record<string, string> = { "(": ")", "[": "]" };

/** Where the quoted text or name that starts at `i` ends; -1 when it does not. A doubled quote stays inside. */
function quoteEnd(text: string, i: number): number {
  const quote = text[i] ?? "";
  for (let j = i + 1; j < text.length; j++) {
    if (text[j] !== quote) continue;
    if (text[j + 1] !== quote) return j;
    j++;
  }
  return -1;
}

/**
 * `a / b` as `try_divide(a, b)`; null when `text` is not one plain division. The last operator outside brackets must be
 * the `/`: `a * b / c` divides `a * b`, and in `a / b * c` or `a / b + c` the division is not the whole text.
 */
export function tryDivide(text: string): string | null {
  // A backslash means different things in different texts; a comment could hide the rest of a line.
  if (/\\|--|\/\*/.test(text)) return null;
  const open: string[] = [];
  let slash = -1;
  // What stood last outside brackets: a value, an operator, or nothing yet.
  let last: "value" | "operator" | undefined;
  for (let i = 0; i < text.length; i++) {
    const c = text[i] ?? "";
    if (/\s/.test(c)) continue;
    if (c === "'" || c === '"' || c === "`") {
      const end = quoteEnd(text, i);
      if (end < 0) return null;
      if (!open.length) {
        if (last === "value" && text[i - 1] !== ".") return null;
        last = "value";
      }
      i = end;
    } else if (CLOSES[c]) {
      open.push(CLOSES[c]);
    } else if (c === ")" || c === "]") {
      if (open.pop() !== c) return null;
      if (!open.length) last = "value";
    } else if (open.length) {
      continue;
    } else if (c === "/" || c === "*" || c === "%") {
      if (last !== "value") return null;
      slash = c === "/" ? i : -1;
      last = "operator";
    } else if (c === "-" || c === "+") {
      if (last === "value") return null;
    } else {
      // A name, a number, a path (`t.price`, `v:a.b`) or a cast (`x::int`). Two words in a row are a keyword's work
      // (`CASE`, `AND`, `DIV`, `INTERVAL`).
      const word = /^(?:[\p{L}\p{N}_$.]|::?)+/u.exec(text.slice(i))?.[0];
      if (!word || (last === "value" && !/^[.:]/.test(word))) return null;
      last = "value";
      i += word.length - 1;
    }
  }
  if (open.length || slash < 0 || last !== "value") return null;
  return `try_divide(${text.slice(0, slash).trim()}, ${text.slice(slash + 1).trim()})`;
}

/** The correction for a failed run of `text`: what to put in place of which part of it. */
export function quickFix(
  s: Pick<Statement, "error"> | undefined,
  text: string,
): { from: number; to: number; insert: string } | null {
  if (s?.error?.class !== "DIVIDE_BY_ZERO") return null;
  const span = errorSpan(s, text);
  const insert = span && tryDivide(text.slice(span.from, span.to));
  return span && insert ? { ...span, insert } : null;
}
