// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An engine's error message as a person reads it: its first sentence is the title, the rest goes below, and the names
// it suggests become a question. What cannot be split without doubt stays whole, as the title. No DOM.
import * as m from "#lib/i18n/gen/sql_failed.ts";
import { memory } from "#lib/i18n/gen/sqlhints.ts";
import { errorHint } from "./hint.ts";

export type Reason = { title: string; text?: string | undefined; hint?: string | undefined };

type Failure = {
  class?: string | null | undefined;
  message?: string | null | undefined;
  hint?: string | null | undefined;
};

/** Whether `c` opens a quoted piece at `i`: an apostrophe inside a word does not. */
const opensQuote = (text: string, i: number, c: string): boolean =>
  c === "`" || c === '"' || (c === "'" && !/\w/.test(text[i - 1] ?? ""));

/** Where the first sentence ends (behind its mark), or the text's length: a dot in a name or a quoted value ends none. */
function sentenceEnd(text: string): number {
  for (let i = 0; i < text.length; i++) {
    const c = text[i] ?? "";
    if (c === "\n") return i;
    if (opensQuote(text, i, c)) {
      const close = text.indexOf(c, i + 1);
      if (close < 0) return text.length;
      i = close;
    } else if (/[.?!]/.test(c) && /^\s+[^\sa-z]/.test(text.slice(i + 1)) && !/\b(e\.g|i\.e)$/.test(text.slice(0, i))) {
      return i + 1;
    }
  }
  return text.length;
}

const SUGGESTED = /\s*Did you mean one of the following\? \[(.+)\]\.?/;

/** The names in "`a`, `s`.`b`"; undefined when it is anything else than a list of names. */
function names(list: string): string[] | undefined {
  const name = "`(?:[^`]|``)+`(?:\\.`(?:[^`]|``)+`)*";
  if (!new RegExp(`^${name}(?:, ${name})*$`).test(list)) return undefined;
  // A name with other characters keeps its backquotes: the statement needs them too.
  return (list.match(new RegExp(name, "g")) ?? []).map((n) => n.replace(/`(\w+)`/g, "$1"));
}

/**
 * The title, the text and the advice of a failure; undefined without a message. `placed`: the page names the line
 * itself, so the one at the message's end goes.
 */
export function reasonOf(f: Failure, placed: boolean, locale?: string): Reason | undefined {
  let message = (f.message ?? "")
    .trim()
    .replace(/^\[[A-Z][\w.]*\]\s*/, "")
    .replace(/\s*SQLSTATE: \w{5}(?=$|\s*\(line)/, "");
  if (placed) message = message.replace(/\s*\(line \d+, pos \d+\)$/, "");
  if (!message) return undefined;
  const list = names(SUGGESTED.exec(message)?.[1] ?? "");
  if (list) message = message.replace(SUGGESTED, "").trim();
  const end = sentenceEnd(message);
  const title = message.slice(0, end).trim().replace(/\.$/, "");
  const rest = message.slice(end).trim();
  const meant = list && m.didYouMean({ names: new Intl.ListFormat(locale, { type: "disjunction" }).format(list) });
  // The engine's own second sentence, or its suggestion, goes before the general advice: that would repeat the title.
  // Only a larger compute is what the engine does not say.
  const advised = !!meant || !!rest.replace(/\(line \d+, pos \d+\)$/, "").trim() || /\bDid you mean\b/i.test(message);
  const advice = errorHint(f.class);
  return {
    title,
    text: [rest, meant].filter(Boolean).join(" ") || undefined,
    hint: f.hint || (advised && advice !== memory() ? undefined : advice),
  };
}
