// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The sections beside a page: what a page puts at its left (a tree, a list) and at its right (settings, details). The
// page names them and the frame draws them, with borders to drag and a layout that is remembered (`Section.svelte`).
//
//   showSection("left", () => ({ label: m.jobs(), body: tree }));   // `tree`: a snippet of the page
//
// On a phone there is no left section; the right one stands under the page where it says `phone`.
import type { Snippet } from "svelte";

export type Side = "left" | "right";

export interface SectionOf {
  /** Its heading, and its name for a screen reader. */
  readonly label: string;
  readonly body: Snippet;
  /** A right section that a phone shows under the page. */
  readonly phone?: boolean;
  /** The details of something the page has open: they are open as long as they are there, and closing them is this. */
  readonly onclose?: () => void;
}

class Sections {
  left = $state.raw<SectionOf>();
  right = $state.raw<SectionOf>();
}
export const sections = new Sections();
/** Whose section each side has. Not state: a cleanup reads a state as it was before the change that runs it. */
const owner: Partial<Record<Side, object>> = {};

/** Shows a section as long as the component that calls this is there; `of` may answer nothing. */
export function showSection(side: Side, of: () => SectionOf | undefined): void {
  $effect.pre(() => {
    const me = {};
    owner[side] = me;
    sections[side] = of();
    // The next page may have put its own there already.
    return () => {
      if (owner[side] === me) sections[side] = undefined;
    };
  });
}
