<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The SQL text (UI16): CodeMirror 6 mounted in a shadow root, so its stylesheet is a
     constructed one the page's `style-src 'self'` does not govern (U2: in the light DOM its theme is not applied).
     Colours are the page's custom properties, which cross the shadow boundary, so both themes keep their contrast.
     Ctrl/Cmd Enter runs; a failed run marks its line. The view is created once; the text is read on demand. -->
<script lang="ts">
  import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
  import {
    Compartment,
    EditorSelection,
    EditorState,
    Prec,
    RangeSet,
    StateEffect,
    StateField,
    Transaction,
    type Extension,
  } from "@codemirror/state";
  import {
    Decoration,
    drawSelection,
    EditorView,
    gutterLineClass,
    highlightSpecialChars,
    keymap,
    lineNumbers,
    type DecorationSet,
  } from "@codemirror/view";
  import { tags } from "@lezer/highlight";
  import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
  import { untrack } from "svelte";
  import { failedNumber } from "./failed-number.ts";

  let {
    initial,
    label,
    readOnly = false,
    plain = false,
    grow = false,
    onRun,
    onChange,
    onSelection,
  }: {
    initial: string;
    label: string;
    readOnly?: boolean;
    /** Text that is not SQL: no SQL colours and no word list. */
    plain?: boolean;
    /** The SQL page's look: on the page's own ground, as high as its text (to a limit), with long lines wrapped. */
    grow?: boolean;
    onRun?: () => void;
    onChange?: (text: string) => void;
    /** Whether some text is selected now (Run becomes "Run selection"). */
    onSelection?: (selected: boolean) => void;
  } = $props();

  let host = $state<HTMLDivElement>();
  let view = $state.raw<EditorView>();
  // Read-only follows the computes the person may use, which load after the page: reconfigured, never remounted.
  const editable = new Compartment();
  // The SQL language loads just after the editor shows (their own chunk: the
  // editor's first paint stays inside its budget, U5); the text is plain for that moment.
  const language = new Compartment();
  // Undo history: emptied when a file's text replaces the editor's.
  const undo = new Compartment();

  // The failed line: a quiet ground and a red number, cleared by the next edit or the next run.
  const markLine = StateEffect.define<number | null>();
  const errorLine = StateField.define<DecorationSet>({
    create: () => Decoration.none,
    update(deco, tr) {
      for (const e of tr.effects) {
        if (!e.is(markLine)) continue;
        if (e.value === null || e.value > tr.state.doc.lines) return Decoration.none;
        const line = tr.state.doc.line(e.value);
        return Decoration.set([Decoration.line({ class: "cm-k-error" }).range(line.from)]);
      }
      return tr.docChanged ? Decoration.none : deco.map(tr.changes);
    },
    provide: (f) => [
      EditorView.decorations.from(f),
      gutterLineClass.from(f, (deco) => {
        const line = deco.iter();
        return line.value ? RangeSet.of([failedNumber.range(line.from)]) : RangeSet.empty;
      }),
    ],
  });

  const ground = untrack(() => (grow ? "var(--bg)" : "var(--bg-subtle)"));
  const theme = EditorView.theme({
    "&": {
      color: "var(--syn-base)",
      backgroundColor: ground,
      ...(untrack(() => grow) ? { maxHeight: "60dvh" } : { height: "100%" }),
      fontSize: "var(--editor-size)",
    },
    ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: "22px", overflow: "auto" },
    ".cm-content": { caretColor: "var(--text)", padding: "10px 0" },
    ".cm-line": { padding: "0 14px" },
    ".cm-gutters": {
      backgroundColor: ground,
      color: "var(--muted)",
      borderRight: untrack(() => grow) ? "0" : "1px solid var(--border)",
    },
    ".cm-lineNumbers .cm-gutterElement": { padding: untrack(() => grow) ? "0 6px 0 16px" : "0 10px 0 14px" },
    ...(untrack(() => grow) ? { ".cm-content, .cm-gutter": { minHeight: "160px" } } : {}),
    // `:focus-within`, not `.cm-focused` (set a moment after the focus): the ring shows the instant Tab lands.
    "&:focus-within, &.cm-focused": { outline: "2px solid var(--focus)", outlineOffset: "-2px" },
    ".cm-cursor": { borderLeftColor: "var(--text)" },
    ".cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection": {
      backgroundColor: "color-mix(in srgb, var(--accent) 28%, transparent)",
    },
    // CodeMirror's wavy line is an SVG `data:` image, which `img-src` refuses: a text decoration instead.
    ".cm-k-error": { backgroundColor: "var(--surface-2)" },
    ".cm-lineNumbers .cm-k-error-n": { color: "var(--err)", fontWeight: "600" },
  });

  // Without a style of its own CodeMirror falls back to colours chosen for a white page.
  const highlight = HighlightStyle.define([
    { tag: tags.keyword, color: "var(--syn-kw)" },
    { tag: [tags.string, tags.special(tags.string)], color: "var(--syn-str)" },
    { tag: [tags.number, tags.bool, tags.null], color: "var(--syn-num)" },
    { tag: [tags.function(tags.variableName), tags.standard(tags.name)], color: "var(--syn-fn)" },
    { tag: [tags.lineComment, tags.blockComment, tags.comment], color: "var(--syn-com)", fontStyle: "italic" },
  ]);

  function extensions(): Extension[] {
    return [
      // CodeMirror's minimal setup without its fallback colours (this editor has its own) and without the
      // `codemirror` package, whose basic setup a bundle cannot always leave out.
      highlightSpecialChars(),
      undo.of(history()),
      drawSelection(),
      keymap.of([...defaultKeymap, ...historyKeymap]),
      lineNumbers(),
      untrack(() => grow) ? EditorView.lineWrapping : [],
      theme,
      syntaxHighlighting(highlight),
      language.of([]),
      errorLine,
      // `tabindex` changes nothing for the keyboard (the content is editable, so already a stop); it tells axe that
      // the scroller holds focusable content (scrollable-region-focusable).
      EditorView.contentAttributes.of({ "aria-label": label, tabindex: "0" }),
      editable.of(EditorState.readOnly.of(untrack(() => readOnly))),
      // Above the default keymap, whose Mod-Enter inserts a blank line.
      Prec.highest(keymap.of([{ key: "Mod-Enter", run: () => (onRun?.(), true), preventDefault: true }])),
      // Chrome's own editing, typing over a selection that spans lines, merges the lines through a `style` attribute
      // that the page's `style-src 'self'` refuses (U2's one CodeMirror violation in a shadow root). The editor makes
      // that change itself instead. A composition (IME) is left to the browser; it never replaces a selection.
      EditorView.domEventHandlers({
        beforeinput(event, v) {
          if (event.inputType !== "insertText" || event.data === null || event.isComposing) return false;
          if (v.state.selection.ranges.every((r) => r.empty)) return false;
          event.preventDefault();
          // Read-only: the browser's edit is refused above; this one is never made.
          if (v.state.readOnly) return true;
          v.dispatch({ ...v.state.replaceSelection(event.data), userEvent: "input.type", scrollIntoView: true });
          return true;
        },
      }),
      EditorView.updateListener.of((u) => {
        if (u.docChanged) onChange?.(u.state.doc.toString());
        if (u.selectionSet || u.docChanged)
          onSelection?.(u.state.sliceDoc(u.state.selection.main.from, u.state.selection.main.to).trim() !== "");
      }),
    ];
  }

  $effect(() => {
    if (!host) return;
    const root = host.shadowRoot ?? host.attachShadow({ mode: "open" });
    const mount = document.createElement("div");
    if (!untrack(() => grow)) mount.style.height = "100%"; // CSSOM: page rules do not reach into the shadow root
    root.replaceChildren(mount);
    const v = new EditorView({
      parent: mount,
      root,
      state: EditorState.create({ doc: untrack(() => initial), extensions: untrack(extensions) }),
    });
    view = v;
    return () => {
      v.destroy();
      if (view === v) view = undefined;
    };
  });

  $effect(() => {
    view?.dispatch({ effects: editable.reconfigure(EditorState.readOnly.of(readOnly)) });
  });

  $effect(() => {
    const v = view;
    if (!v || untrack(() => plain)) return;
    let live = true;
    void import("./assist.ts").then((a) => {
      if (live) v.dispatch({ effects: language.reconfigure(a.sqlSupport()) });
    });
    return () => {
      live = false;
    };
  });

  /** The whole text, the selected text, and where the selection starts (0-based line, 0-based column). */
  export function read(): { doc: string; selection: string; selectionLine: number; selectionColumn: number } {
    if (!view) return { doc: initial, selection: "", selectionLine: 0, selectionColumn: 0 };
    const s = view.state;
    const r = s.selection.main;
    const line = s.doc.lineAt(r.from);
    return {
      doc: s.doc.toString(),
      selection: s.sliceDoc(r.from, r.to),
      selectionLine: line.number - 1,
      selectionColumn: r.from - line.from,
    };
  }

  /**
   * Marks the failed line (1-based); null clears the mark. With `go`, also puts the cursor at the line and column and
   * focuses the editor (the "Go to line" button): a run that fails never takes the focus by itself.
   */
  export function mark(line: number | null, column?: number, go = false): void {
    if (!view) return;
    const effects = [markLine.of(line)];
    if (line === null || line > view.state.doc.lines || !go) {
      view.dispatch({ effects });
      return;
    }
    const l = view.state.doc.line(line);
    const at = Math.min(l.to, l.from + Math.max(0, (column ?? 1) - 1));
    view.dispatch({ effects, selection: EditorSelection.cursor(at), scrollIntoView: true });
    view.focus();
  }

  /**
   * Puts a file's text in the editor (an opened or reloaded file): the cursor goes to the start, the mark is cleared
   * and undo starts over (no step of the last text is undone into this one, even when the text is the same).
   */
  export function replace(text: string): void {
    if (!view) return;
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: text },
      selection: EditorSelection.cursor(0),
      effects: [markLine.of(null), undo.reconfigure([])],
      annotations: Transaction.addToHistory.of(false),
    });
    view.dispatch({ effects: undo.reconfigure(history()) });
  }

  /**
   * Puts `text` in place of the selection (or at the cursor) as one undo step, then focuses the editor. Nothing
   * changes while the editor is read-only.
   */
  export function insert(text: string): void {
    if (!view || view.state.readOnly) return;
    view.dispatch(view.state.replaceSelection(text), { scrollIntoView: true, userEvent: "input.paste" });
    view.focus();
  }

  /**
   * Puts `insert` in place of a part of the text (a correction the person pressed) as one undo step, then focuses the
   * editor after it. `from` and `to` count from `start`, a 0-based line and column.
   */
  export function correct(
    start: { line: number; column: number },
    { from, to, insert }: { from: number; to: number; insert: string },
  ): void {
    if (!view || view.state.readOnly || start.line >= view.state.doc.lines) return;
    const base = view.state.doc.line(start.line + 1).from + start.column;
    if (base + to > view.state.doc.length) return;
    view.dispatch({
      changes: { from: base + from, to: base + to, insert },
      selection: EditorSelection.cursor(base + from + insert.length),
      scrollIntoView: true,
      userEvent: "input",
    });
    view.focus();
  }

  export function focus(): void {
    view?.focus();
  }
</script>

<div class={["sqlx-ed", grow && "sqlx-ed--grow"]} bind:this={host}></div>
