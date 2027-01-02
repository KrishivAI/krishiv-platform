// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where a panel stands in the grid, written through the CSSOM as `style-src 'self'` refuses a `style` attribute
// (see `#lib/sql/cssom.ts`). The stylesheet reads the properties only where the grid has its 12 columns.
import type { Attachment } from "svelte/attachments";
import type { Grid } from "./document.ts";
import type { Lines } from "./flow.ts";

/** `lines`: the rows it takes where a row is as high as what it shows. */
export function placed(g: Grid, lines?: Lines): Attachment<HTMLElement> {
  return (element) => {
    element.style.setProperty("--x", String(g.x + 1));
    element.style.setProperty("--y", String(g.y + 1));
    element.style.setProperty("--w", String(g.w));
    element.style.setProperty("--h", String(g.h));
    if (!lines) return;
    element.style.setProperty("--from", String(lines.from));
    element.style.setProperty("--to", String(lines.to));
  };
}
