// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How and why a dataset was refreshed, in words. Apart from the flow's words, because the catalog shows them too.
import * as m from "#lib/i18n/gen/pipelines-refresh.ts";

/** How the engine refreshed it. A method that this console does not know is shown as it is. */
export function methodText(method: string): string {
  switch (method.toLowerCase()) {
    case "initial":
      return m.firstFill();
    case "incremental":
      return m.onlyChanged();
    case "full":
      return m.inFull();
    default:
      return method;
  }
}

/** Why it was refreshed that way: the engine's words, and all its codes where it gave no words. Never translated. */
export function whyText(of: {
  reason_text?: string | undefined;
  reasons?: readonly string[] | undefined;
  /** The words, or the main one of the codes. */
  reason?: string | undefined;
}): string | undefined {
  if (of.reason_text) return of.reason_text;
  const codes = of.reasons ?? [];
  return (of.reason && !codes.includes(of.reason) ? of.reason : codes.join(", ")) || undefined;
}
