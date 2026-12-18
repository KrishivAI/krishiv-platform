<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One notebook cell's text: CodeMirror 6 in a shadow root, as the SQL editor (its
     stylesheet is a constructed one the page's `style-src 'self'` does not govern). The height follows the text.
     Shift Enter runs and moves on, Ctrl/Cmd Enter runs, Esc leaves the cell for command mode. SQL cells get the SQL
     grammar (the SQL editor's chunk, loaded after the cell shows); Python and Markdown are plain text until the
     Python grammar is approved (design question). -->
<script lang="ts">
  import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
  import { Compartment, EditorState, Prec, type Extension } from "@codemirror/state";
  import { drawSelection, EditorView, highlightSpecialChars, keymap } from "@codemirror/view";
  import { tags } from "@lezer/highlight";
  import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
  import { untrack } from "svelte";
  import type { CellKind } from "./model.ts";

  let {
    initial,
    label,
    kind,
    readOnly = false,
    onChange,
    onRun,
    onEscape,
    onFocus,
  }: {
    initial: string;
    label: string;
    kind: CellKind;
    readOnly?: boolean;
    onChange?: (text: string) => void;
    /** Run the cell; `advance` (Shift Enter) moves to the next cell after. */
    onRun?: (advance: boolean) => void;
    onEscape?: () => void;
    onFocus?: () => void;
  } = $props();

  let host = $state<HTMLDivElement>();
  let view = $state.raw<EditorView>();
  const editable = new Compartment();
  const language = new Compartment();
  // The label names the cell's place, which moves when cells are added, moved or deleted above it.
  const labelled = new Compartment();

  const theme = EditorView.theme({
    "&": { color: "var(--syn-base)", backgroundColor: "var(--bg-subtle)", fontSize: "13.5px" },
    ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: "22px" },
    ".cm-content": { caretColor: "var(--text)", padding: "8px 0", minHeight: "22px" },
    ".cm-line": { padding: "0 12px" },
    "&:focus-within, &.cm-focused": { outline: "2px solid var(--focus)", outlineOffset: "-2px" },
    ".cm-cursor": { borderLeftColor: "var(--text)" },
    ".cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection": {
      backgroundColor: "color-mix(in srgb, var(--accent) 28%, transparent)",
    },
    ".cm-lintRange-error": { backgroundImage: "none", textDecoration: "underline wavy var(--err)" },
    ".cm-tooltip": { backgroundColor: "var(--bg)", color: "var(--text)", border: "1px solid var(--border)" },
  });

  const highlight = HighlightStyle.define([
    { tag: tags.keyword, color: "var(--syn-kw)", fontWeight: "600" },
    { tag: [tags.string, tags.special(tags.string)], color: "var(--syn-str)" },
    { tag: [tags.number, tags.bool, tags.null], color: "var(--syn-num)" },
    { tag: [tags.function(tags.variableName), tags.standard(tags.name)], color: "var(--syn-fn)" },
    { tag: [tags.lineComment, tags.blockComment, tags.comment], color: "var(--syn-com)", fontStyle: "italic" },
  ]);

  function extensions(): Extension[] {
    return [
      highlightSpecialChars(),
      history(),
      drawSelection(),
      // Above the default keymap, whose Mod-Enter inserts a blank line and whose Escape only moves the selection.
      Prec.highest(
        keymap.of([
          { key: "Shift-Enter", run: () => (onRun?.(true), true), preventDefault: true },
          { key: "Mod-Enter", run: () => (onRun?.(false), true), preventDefault: true },
          { key: "Escape", run: () => (onEscape?.(), true) },
        ]),
      ),
      keymap.of([...defaultKeymap, ...historyKeymap]),
      theme,
      syntaxHighlighting(highlight),
      language.of([]),
      EditorView.lineWrapping,
      labelled.of(EditorView.contentAttributes.of({ "aria-label": untrack(() => label) })),
      editable.of(EditorState.readOnly.of(untrack(() => readOnly))),
      // As the SQL editor: typing over a multi-line selection is made by the editor, not Chrome's `style` merge.
      EditorView.domEventHandlers({
        beforeinput(event, v) {
          if (event.inputType !== "insertText" || event.data === null || event.isComposing) return false;
          if (v.state.selection.ranges.every((r) => r.empty)) return false;
          event.preventDefault();
          if (v.state.readOnly) return true;
          v.dispatch({ ...v.state.replaceSelection(event.data), userEvent: "input.type", scrollIntoView: true });
          return true;
        },
        focus() {
          onFocus?.();
          return false;
        },
      }),
      EditorView.updateListener.of((u) => {
        if (u.docChanged) onChange?.(u.state.doc.toString());
      }),
    ];
  }

  $effect(() => {
    if (!host) return;
    const root = host.shadowRoot ?? host.attachShadow({ mode: "open" });
    const mount = document.createElement("div");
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
    view?.dispatch({ effects: labelled.reconfigure(EditorView.contentAttributes.of({ "aria-label": label })) });
  });

  $effect(() => {
    const v = view;
    if (!v) return;
    if (kind !== "sql") {
      v.dispatch({ effects: language.reconfigure([]) });
      return;
    }
    let live = true;
    void import("#lib/sql/assist.ts").then((a) => {
      if (live) v.dispatch({ effects: language.reconfigure(a.sqlSupport(() => undefined)) });
    });
    return () => {
      live = false;
    };
  });

  /** The cell's text now. */
  export function text(): string {
    return view ? view.state.doc.toString() : initial;
  }

  export function focus(): void {
    view?.focus();
  }
</script>

<div class="nb-ed" bind:this={host}></div>
