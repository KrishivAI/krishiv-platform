// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The SQL editor's language support, loaded after the editor shows: Spark SQL highlighting, names offered as you
// type and the text's first parse error underlined after a pause, both from the control call `…/statements:complete`
// (a failed call shows nothing). Its own chunk, so the editor's first paint stays in budget.
import { autocompletion, type CompletionContext, type CompletionResult } from "@codemirror/autocomplete";
import { sql, SQLDialect, StandardSQL } from "@codemirror/lang-sql";
import { linter, type Diagnostic } from "@codemirror/lint";
import type { Extension } from "@codemirror/state";
import { ViewPlugin, type EditorView } from "@codemirror/view";
import { completionType, parseErrorRange, type StatementCompletion } from "./model.ts";

/** Completion and the parse error for `text` with the cursor at `cursor`; null when the call failed. */
export type Complete = (text: string, cursor: number, signal: AbortSignal) => Promise<StatementCompletion | null>;

/**
 * Spark SQL's lexical rules for highlighting (parse errors come from the server): back quotes delimit an identifier
 * (`` `a.b` `` is one name), double quotes a string as single quotes do, and a backslash escapes in a string.
 */
export const sparkSql = SQLDialect.define({
  ...StandardSQL.spec,
  identifierQuotes: "`",
  doubleQuotedStrings: true,
  backslashEscapes: true,
});

/** `complete` is read at each call (the page's compute may change); without one, only the language. */
export function sqlSupport(complete: () => Complete | undefined): Extension[] {
  /** A pause this long after the last edit asks for the parse error. */
  const LINT_DELAY_MS = 750;

  async function names(ctx: CompletionContext): Promise<CompletionResult | null> {
    const call = complete();
    const word = ctx.matchBefore(/[\p{L}\p{N}_]+$/u);
    if (!call || (!word && !ctx.explicit)) return null;
    const abort = new AbortController();
    ctx.addEventListener("abort", () => abort.abort(), { onDocChange: true });
    const answer = await call(ctx.state.doc.toString(), ctx.pos, abort.signal);
    if (!answer || ctx.aborted || answer.items.length === 0) return null;
    return {
      from: Math.min(Math.max(answer.from, 0), ctx.pos),
      options: answer.items.map((i) => ({ label: i.label, type: completionType(i.kind), detail: i.detail })),
      validFor: /^[\p{L}\p{N}_]*$/u,
    };
  }

  // The parse call in flight per editor: the next edit, the next call or the editor's end aborts it.
  const parses = new WeakMap<EditorView, AbortController>();
  const stopParse = (v: EditorView) => {
    parses.get(v)?.abort();
    parses.delete(v);
  };
  const parseOwner = ViewPlugin.define((v) => ({
    update: (u) => {
      if (u.docChanged) stopParse(v);
    },
    destroy: () => stopParse(v),
  }));

  async function parseErrors(v: EditorView): Promise<Diagnostic[]> {
    const call = complete();
    const text = v.state.doc.toString();
    stopParse(v);
    if (!call || text.trim() === "") return [];
    const abort = new AbortController();
    parses.set(v, abort);
    let answer: StatementCompletion | null;
    try {
      answer = await call(text, text.length, abort.signal);
    } catch {
      answer = null; // aborted: an older text's answer
    } finally {
      if (parses.get(v) === abort) parses.delete(v);
    }
    const e = answer?.parse_error;
    // The text changed while the call ran: its answer is about an older text.
    if (!e || v.state.doc.toString() !== text) return [];
    const range = parseErrorRange(text, e);
    if (!range) return [];
    const message = e.error_class ? `${e.message} [${e.error_class}]` : e.message;
    return [{ ...range, severity: "error", message, source: "Krishiv" }];
  }

  return [
    sql({ dialect: sparkSql }),
    parseOwner,
    autocompletion({ override: [names], icons: false }),
    linter(parseErrors, { delay: LINT_DELAY_MS }),
  ];
}
