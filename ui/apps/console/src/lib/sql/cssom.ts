// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Sizes written through the CSSOM (`element.style.setProperty`), which the page's `style-src 'self'` allows, where
// a `style` attribute would be refused (ESLint's svelte/no-inline-styles keeps them out of the markup). Used as
// `{@attach px("width", n)}`; Svelte runs the attachment again when `n` changes.
import type { Attachment } from "svelte/attachments";

export function px(property: "width" | "height" | "left" | "top", value: number): Attachment<HTMLElement> {
  return (element) => {
    element.style.setProperty(property, `${Math.max(0, value)}px`);
  };
}
