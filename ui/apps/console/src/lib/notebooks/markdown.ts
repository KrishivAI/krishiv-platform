// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A small Markdown reader for notebook outputs and Markdown cells: headings, paragraphs,
// lists, quotes, fenced code, rules, and inline code, strong, emphasis and links. It builds plain data that
// `Markdown.svelte` renders as elements: no HTML in the text is ever interpreted, and a link keeps only an
// `http:`, `https:` or `mailto:` address (anything else shows as text). No DOM, no calls.

export type Inline =
  | { t: "text"; v: string }
  | { t: "code"; v: string }
  | { t: "strong"; c: Inline[] }
  | { t: "em"; c: Inline[] }
  | { t: "link"; href: string; c: Inline[] };

export type Block =
  | { t: "h"; level: 1 | 2 | 3 | 4 | 5 | 6; c: Inline[] }
  | { t: "p"; c: Inline[] }
  | { t: "pre"; v: string }
  | { t: "ul"; items: Inline[][] }
  | { t: "ol"; start: number; items: Inline[][] }
  | { t: "quote"; c: Block[] }
  | { t: "hr" };

const SAFE_LINK = /^(https?:\/\/|mailto:)/i;

/** The address of a link, or `undefined` when it is not one the page opens. */
export function safeHref(href: string): string | undefined {
  const h = href.trim();
  return SAFE_LINK.test(h) ? h : undefined;
}

/**
 * Finds `[text](address)` in one pass over the text: the next `]`, and the address after it, are looked up once
 * however many `[` come before them.
 */
function linkFinder(src: string): (open: number) => { label: string; href: string; end: number } | undefined {
  let close = -2;
  let address: { href: string; end: number } | undefined;
  return (open) => {
    // -1 stays: no `]` follows any later `[` either.
    if (close !== -1 && close < open) {
      close = src.indexOf("]", open + 1);
      address = undefined;
      if (close !== -1 && src[close + 1] === "(") {
        const at = /[^)\s]*/y;
        at.lastIndex = close + 2;
        const href = at.exec(src)?.[0] ?? "";
        const end = close + 2 + href.length;
        if (src[end] === ")") address = { href, end: end + 1 };
      }
    }
    return address && close > open ? { label: src.slice(open + 1, close), ...address } : undefined;
  };
}

/** Inline Markdown: `code`, **strong** / __strong__, *em* / _em_, [text](address). */
export function inline(src: string): Inline[] {
  const out: Inline[] = [];
  let text = "";
  const flush = () => {
    if (text) out.push({ t: "text", v: text });
    text = "";
  };
  const link = linkFinder(src);
  let i = 0;
  while (i < src.length) {
    const ch = src[i];
    if (ch === "\\" && i + 1 < src.length && /[\\`*_[\]()#>+\-.!]/.test(src[i + 1] ?? "")) {
      text += src[i + 1];
      i += 2;
      continue;
    }
    if (ch === "`") {
      const end = src.indexOf("`", i + 1);
      if (end > i) {
        flush();
        out.push({ t: "code", v: src.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }
    if ((ch === "*" || ch === "_") && src[i + 1] === ch) {
      const end = src.indexOf(ch + ch, i + 2);
      if (end > i + 2) {
        flush();
        out.push({ t: "strong", c: inline(src.slice(i + 2, end)) });
        i = end + 2;
        continue;
      }
    }
    if ((ch === "*" || ch === "_") && src[i + 1] !== " " && src[i + 1] !== undefined) {
      const end = src.indexOf(ch, i + 1);
      if (end > i + 1 && src[end - 1] !== " ") {
        flush();
        out.push({ t: "em", c: inline(src.slice(i + 1, end)) });
        i = end + 1;
        continue;
      }
    }
    if (ch === "[") {
      const found = link(i);
      if (found) {
        const href = safeHref(found.href);
        flush();
        const c = inline(found.label);
        if (href === undefined) for (const part of c) out.push(part);
        else out.push({ t: "link", href, c });
        i = found.end;
        continue;
      }
    }
    text += ch;
    i++;
  }
  flush();
  return out;
}

/** Text past this length shows as it is, unread: a page of it would not be read either. */
const MAX_CHARS = 200_000;
/** Quotes inside quotes past this depth show as text. */
const MAX_DEPTH = 16;

const HEADING = /^(#{1,6})\s/;
const BULLET = /^\s{0,3}[-*+]\s+(.*)$/;
const ORDERED = /^\s{0,3}(\d{1,9})[.)]\s+(.*)$/;
const FENCE = /^\s{0,3}(```|~~~)/;
const RULE = /^\s{0,3}([-*_])(\s*\1){2,}\s*$/;
const QUOTE = /^\s{0,3}>\s?(.*)$/;

/** A heading's text: without the space around it, and without the closing `#`s that follow a space. */
function headingText(line: string, level: number): string {
  const text = line.slice(level).trim();
  let end = text.length;
  while (end > 0 && text[end - 1] === "#") end--;
  return end === 0 || (end < text.length && /\s/.test(text[end - 1] ?? "")) ? text.slice(0, end).trimEnd() : text;
}

/** Block Markdown; never throws, any text is some blocks, in time that grows with its length. */
export function markdown(src: string): Block[] {
  return src.length > MAX_CHARS ? [{ t: "pre", v: src }] : blocksOf(src, 0);
}

function blocksOf(src: string, depth: number): Block[] {
  const lines = src.replace(/\r\n?/g, "\n").split("\n");
  const blocks: Block[] = [];
  let i = 0;
  const startsBlock = (l: string) =>
    HEADING.test(l) || FENCE.test(l) || RULE.test(l) || QUOTE.test(l) || BULLET.test(l) || ORDERED.test(l);
  while (i < lines.length) {
    const line = lines[i] ?? "";
    if (line.trim() === "") {
      i++;
      continue;
    }
    const fence = FENCE.exec(line);
    if (fence) {
      const body: string[] = [];
      i++;
      while (i < lines.length && !(lines[i] ?? "").trimStart().startsWith(fence[1] ?? "```"))
        body.push(lines[i++] ?? "");
      i++;
      blocks.push({ t: "pre", v: body.join("\n") });
      continue;
    }
    const h = HEADING.exec(line);
    if (h) {
      const level = (h[1] ?? "#").length as 1 | 2 | 3 | 4 | 5 | 6;
      blocks.push({ t: "h", level, c: inline(headingText(line, level)) });
      i++;
      continue;
    }
    if (RULE.test(line)) {
      blocks.push({ t: "hr" });
      i++;
      continue;
    }
    if (depth < MAX_DEPTH && QUOTE.test(line)) {
      const body: string[] = [];
      while (i < lines.length && QUOTE.test(lines[i] ?? "")) body.push(QUOTE.exec(lines[i++] ?? "")?.[1] ?? "");
      blocks.push({ t: "quote", c: blocksOf(body.join("\n"), depth + 1) });
      continue;
    }
    const list = BULLET.test(line) ? BULLET : ORDERED.test(line) ? ORDERED : undefined;
    if (list) {
      const items: Inline[][] = [];
      const start = list === ORDERED ? Number(ORDERED.exec(line)?.[1] ?? "1") : 1;
      while (i < lines.length && list.test(lines[i] ?? "")) {
        const m = list.exec(lines[i++] ?? "");
        let text = (list === ORDERED ? m?.[2] : m?.[1]) ?? "";
        // A continuation line (indented, not a new item or block) joins the item.
        while (i < lines.length && /^\s+\S/.test(lines[i] ?? "") && !startsBlock(lines[i] ?? "")) {
          text += ` ${(lines[i++] ?? "").trim()}`;
        }
        items.push(inline(text));
      }
      blocks.push(list === ORDERED ? { t: "ol", start, items } : { t: "ul", items });
      continue;
    }
    const para: string[] = [];
    while (i < lines.length && (lines[i] ?? "").trim() !== "" && (para.length === 0 || !startsBlock(lines[i] ?? ""))) {
      para.push((lines[i++] ?? "").trim());
    }
    blocks.push({ t: "p", c: inline(para.join(" ")) });
  }
  return blocks;
}
