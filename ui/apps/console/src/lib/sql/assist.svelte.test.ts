// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The parse-error call in a real editor (jsdom): an edit or the editor's end aborts the call in flight.
import { forceLinting } from "@codemirror/lint";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, describe, expect, it } from "vitest";
import { sqlSupport, type Complete } from "./assist.ts";
import type { StatementCompletion } from "./model.ts";

/** A `complete` whose calls never answer; each call's signal is kept. */
function held() {
  const signals: AbortSignal[] = [];
  const complete: Complete = (_text, _cursor, signal) => {
    signals.push(signal);
    return new Promise<StatementCompletion | null>(() => {});
  };
  return { signals, complete };
}

const views: EditorView[] = [];
function editor(complete: Complete, doc = "SELECT 1"): EditorView {
  const v = new EditorView({
    parent: document.body,
    state: EditorState.create({ doc, extensions: sqlSupport(() => complete) }),
  });
  views.push(v);
  return v;
}

/** Lets the linter start its call. */
const settle = () => new Promise((r) => setTimeout(r, 0));

describe("parse errors", () => {
  afterEach(() => {
    for (const v of views.splice(0)) v.destroy();
  });

  it("an edit aborts the call about the older text", async () => {
    const h = held();
    const v = editor(h.complete);
    forceLinting(v);
    await settle();
    expect(h.signals).toHaveLength(1);
    expect(h.signals[0]?.aborted).toBe(false);
    v.dispatch({ changes: { from: v.state.doc.length, insert: " + 1" } });
    expect(h.signals[0]?.aborted).toBe(true);
  });

  it("the editor's end aborts the call in flight", async () => {
    const h = held();
    const v = editor(h.complete);
    forceLinting(v);
    await settle();
    expect(h.signals[0]?.aborted).toBe(false);
    v.destroy();
    expect(h.signals[0]?.aborted).toBe(true);
  });
});
