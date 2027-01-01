<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A panel on the editor's grid: the same panel as on the page, with a handle that opens its settings (a click),
     moves it (a drag, the arrow keys) and resizes it (its corner, Shift and the arrow keys). -->
<script lang="ts">
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards-panel.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import type { Grid, Panel, PanelRun } from "./document.ts";
  import Tile from "./Tile.svelte";

  let {
    ws,
    panel,
    run,
    hint,
    renewing,
    now,
    chosen,
    keysId,
    retry,
    choose,
    move,
    settle,
    putBack,
  }: {
    ws: string;
    panel: Panel;
    run: PanelRun | undefined;
    hint: string | undefined;
    renewing: boolean;
    now: number;
    chosen: boolean;
    /** The id of the text that tells the keys. */
    keysId: string;
    retry: () => void;
    choose: () => void;
    /** Another place while it is moved; `settle` ends the move and `putBack` undoes it. */
    move: (to: Grid) => void;
    settle: () => void;
    putBack: () => void;
  } = $props();

  type Drag = { what: "move" | "size"; left: number; top: number; from: Grid; column: number; row: number };
  let drag: Drag | null = null;
  /** The click that ends a drag opens nothing. */
  let moved = false;

  /** Where the pointer is on the grid, so that a page scrolled meanwhile counts too. */
  function at(event: PointerEvent): { grid: HTMLElement; left: number; top: number } | null {
    const grid = (event.currentTarget as HTMLElement).closest<HTMLElement>(".db-grid");
    if (!grid) return null;
    const box = grid.getBoundingClientRect();
    return { grid, left: event.clientX - box.left, top: event.clientY - box.top };
  }

  function grab(event: PointerEvent, what: Drag["what"]) {
    const p = at(event);
    if (!p || event.button !== 0) return;
    const style = getComputedStyle(p.grid);
    const gap = parseFloat(style.columnGap) || 0;
    drag = {
      what,
      left: p.left,
      top: p.top,
      from: panel.grid,
      column: (p.grid.clientWidth + gap) / 12,
      row: (parseFloat(style.gridAutoRows) || 56) + (parseFloat(style.rowGap) || 0),
    };
    moved = false;
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  }

  function pull(event: PointerEvent) {
    const p = drag && at(event);
    if (!drag || !p) return;
    const dx = Math.round((p.left - drag.left) / drag.column);
    const dy = Math.round((p.top - drag.top) / drag.row);
    if (!moved && dx === 0 && dy === 0) return;
    moved = true;
    const { x, y, w, h } = drag.from;
    move(drag.what === "move" ? { x: x + dx, y: y + dy, w, h } : { x, y, w: w + dx, h: h + dy });
  }

  function drop() {
    if (!drag) return;
    drag = null;
    if (moved) settle();
  }

  function stop() {
    if (drag) moved = true;
    drag = null;
    putBack();
  }

  const STEPS: Readonly<Record<string, readonly [number, number]>> = {
    ArrowLeft: [-1, 0],
    ArrowRight: [1, 0],
    ArrowUp: [0, -1],
    ArrowDown: [0, 1],
  };
  function key(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      stop();
      return;
    }
    const step = STEPS[event.key];
    if (!step || event.altKey || event.ctrlKey || event.metaKey) return;
    event.preventDefault();
    const { x, y, w, h } = panel.grid;
    move(event.shiftKey ? { x, y, w: w + step[0], h: h + step[1] } : { x: x + step[0], y: y + step[1], w, h });
  }
</script>

{#snippet tools()}
  <button
    class="k-btn k-btn--ghost k-btn--sm k-btn--icon db-handle"
    id="handle-{panel.id}"
    aria-label={e.move({ title: panel.title || m.untitled() })}
    aria-describedby={keysId}
    aria-pressed={chosen}
    onclick={() => {
      if (!moved) choose();
      moved = false;
    }}
    onkeydown={key}
    onblur={() => {
      if (!drag) settle();
    }}
    onpointerdown={(event) => grab(event, "move")}
    onpointermove={pull}
    onpointerup={drop}
    onpointercancel={stop}
  >
    <Icon name="menu" small />
  </button>
{/snippet}

{#snippet corner()}
  <span
    class="db-corner"
    role="presentation"
    onpointerdown={(event) => grab(event, "size")}
    onpointermove={pull}
    onpointerup={drop}
    onpointercancel={stop}
  ></span>
{/snippet}

<Tile {ws} {panel} {run} {hint} {renewing} {now} {chosen} {retry} {tools} {corner} />
