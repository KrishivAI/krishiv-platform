// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How wide the sections beside a page may be: neither narrower than a name, nor so wide that the page between them has
// no room.
import type { Side } from "./sections.svelte.ts";

export const MIN = 160;
/** What the page keeps between the sections. */
export const PAGE_MIN = 320;
/** The menu and the two borders. */
const FIXED = 74;
/** One press of an arrow key. */
export const STEP = 24;
export const START: Readonly<Record<Side, number>> = { left: 260, right: 340 };
/** Below these window widths a section starts closed, until the person opens it. */
const OPEN_FROM: Readonly<Record<Side, number>> = { left: 1024, right: 1200 };

export interface Layout {
  readonly width: Readonly<Record<Side, number>>;
  /** Whether the person closed or opened it; nothing where they did neither. */
  readonly open: Readonly<Partial<Record<Side, boolean>>>;
}

export const DEFAULT: Layout = { width: START, open: {} };

export function isOpen(layout: Layout, side: Side, window: number): boolean {
  return layout.open[side] ?? window >= OPEN_FROM[side];
}

/** The widest `side` may be, next to a section of `other` pixels. */
export const roomFor = (window: number, other: number): number => Math.max(MIN, window - FIXED - PAGE_MIN - other);

/** The widths to draw; the right section gives way first. `has`: the sections the page has. */
export function widths(layout: Layout, has: Readonly<Record<Side, boolean>>, window: number): Record<Side, number> {
  const wanted = (side: Side) => (has[side] && isOpen(layout, side, window) ? layout.width[side] : 0);
  const left = Math.min(wanted("left"), roomFor(window, 0));
  const right = Math.min(wanted("right"), roomFor(window, left));
  return { left, right };
}

/** The layout after `side` was dragged or stepped to `to`: under half the least width it closes. */
export function resized(layout: Layout, side: Side, to: number, most: number): Layout {
  if (to < MIN / 2) return { ...layout, open: { ...layout.open, [side]: false } };
  return {
    width: { ...layout.width, [side]: Math.round(Math.min(Math.max(to, MIN), most)) },
    open: { ...layout.open, [side]: true },
  };
}

/** What `rememberSectionWidths` stored, or the start where that is not a layout. */
export function parseLayout(stored: string | null): Layout {
  try {
    const v = JSON.parse(stored ?? "null") as Partial<Layout> | null;
    const width = (side: Side) => {
      const n = v?.width?.[side];
      return typeof n === "number" && n >= MIN && n < 10_000 ? n : START[side];
    };
    const open: Partial<Record<Side, boolean>> = {};
    for (const side of ["left", "right"] as const) {
      const o = v?.open?.[side];
      if (typeof o === "boolean") open[side] = o;
    }
    return { width: { left: width("left"), right: width("right") }, open };
  } catch {
    return DEFAULT;
  }
}
