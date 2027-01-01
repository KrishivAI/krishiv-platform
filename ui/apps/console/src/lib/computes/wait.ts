// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// On its own, so that a page that only runs on a compute does not load the words of the whole list.
import * as m from "#lib/i18n/gen/compute-wait.ts";
import type { Compute } from "./model.ts";

/** What a start that is tried again waits for. Every port taken comes as an unreachable backend, with the word for it in
 * the server's own text. */
export function waitText(waits: NonNullable<Compute["start_waiting"]>): string {
  if (waits.message.includes("port_range_exhausted")) return m.full();
  if (waits.reason === "local_user_freeing") return m.freeing();
  return waits.reason === "backend_unavailable" ? m.unreachable() : m.other();
}
