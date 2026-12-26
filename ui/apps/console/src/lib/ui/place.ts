// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where a `position: fixed` panel (a help popover, a row's menu) goes: beside its button and inside the screen.

const EDGE = 8;

/** Puts `panel` under `button`, or over it in the lower part of the screen. `end` lines up their right edges. */
export function place(button: HTMLElement, panel: HTMLElement, wanted = panel.offsetWidth, end = false) {
  const at = button.getBoundingClientRect();
  const screen = document.documentElement;
  const width = Math.min(wanted, screen.clientWidth - 2 * EDGE);
  const below = at.bottom < screen.clientHeight * 0.6;
  const left = end ? at.right - width : at.left;
  Object.assign(panel.style, {
    width: `${width}px`,
    left: `${Math.max(EDGE, Math.min(left, screen.clientWidth - width - EDGE))}px`,
    right: "auto",
    top: below ? `${at.bottom + 4}px` : "auto",
    bottom: below ? "auto" : `${screen.clientHeight - at.top + 4}px`,
    maxHeight: `${(below ? screen.clientHeight - at.bottom : at.top) - 2 * EDGE}px`,
  });
}
