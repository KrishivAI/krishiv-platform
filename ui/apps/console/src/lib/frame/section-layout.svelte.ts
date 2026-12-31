// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The layout of the sections as it is now, for the sections and for the buttons that open and close them.
import { rememberSectionWidths, sectionWidths } from "#lib/prefs.ts";
import { isOpen, type Layout, parseLayout, resized, roomFor, START, widths } from "./section-size.ts";
import { sections, type Side } from "./sections.svelte.ts";

class SectionLayout {
  #layout = $state.raw<Layout>(parseLayout(sectionWidths()));
  /** The window's width; the frame's sections keep it. */
  window = $state(innerWidth);

  readonly width = $derived(widths(this.#layout, { left: !!sections.left, right: !!sections.right }, this.window));

  most(side: Side): number {
    return roomFor(this.window, this.width[side === "left" ? "right" : "left"]);
  }
  /** `keep`: also for the next page load; not at each step of a drag. */
  resize(side: Side, to: number, keep = true): void {
    this.#layout = resized(this.#layout, side, to, this.most(side));
    if (keep) this.keep();
  }
  /** Closed, and `width` wide when it is opened again. */
  shut(side: Side, width: number): void {
    if (width === 0) return;
    const { width: all, open } = this.#layout;
    this.#layout = { width: { ...all, [side]: width }, open: { ...open, [side]: false } };
  }
  keep(): void {
    rememberSectionWidths(JSON.stringify(this.#layout));
  }
  toggle(side: Side): void {
    const open = !isOpen(this.#layout, side, this.window);
    this.#layout = { ...this.#layout, open: { ...this.#layout.open, [side]: open } };
    this.keep();
  }
  /** Open, for what the person just asked to see; not kept for the next page load. */
  show(side: Side): void {
    this.#layout = { ...this.#layout, open: { ...this.#layout.open, [side]: true } };
  }
  reset(side: Side): void {
    this.resize(side, START[side]);
  }
}
export const layout = new SectionLayout();
