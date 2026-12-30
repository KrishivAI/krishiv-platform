// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's overview, `/org`: its read, and the words of what it says.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/overview.ts";
import { keys } from "#lib/query.ts";

export type Overview = components["schemas"]["Overview"];
export type Attention = Overview["attention"][number];

/** What the page watches. The overview counts over people, teams, tokens, workspaces and settings, so it is a subject
 * of its own, read again on every tick, rather than one that each of their changes must name. */
export const OVERVIEW_WATCH = ["overview.read"] as const;

/** The overview; always read again when the page opens, as it counts what other pages change. */
export const overviewQuery = () => ({
  queryKey: [...keys.org(), "overview"] as const,
  queryFn: async () => body(await api.GET("/api/v1/org/overview")),
  staleTime: 0,
});

export function editionWord(edition: Overview["organization"]["edition"]): string {
  switch (edition) {
    case "open":
      return m.editionOpen();
    case "enterprise":
      return m.editionEnterprise();
    case "cloud":
      return m.editionCloud();
    default:
      return edition; // an edition this console does not know yet
  }
}

function systemText(system: Overview["system"]): string {
  if (system?.state === "failing") return m.systemFailing();
  if (system?.state === "unavailable") return m.systemUnavailable();
  return m.systemAttention();
}

/** What an attention line says; `undefined` for a kind this console does not know yet, which is left out. */
export function attentionText(a: Attention, system: Overview["system"]): string | undefined {
  const count = a.count ?? 0;
  switch (a.kind) {
    case "system":
      return systemText(system);
    case "single_administrator":
      return m.attentionSingleAdministrator();
    case "needs_reset":
      return m.attentionNeedsReset({ count });
    case "invitations_expired":
      return m.attentionExpired({ count });
    case "invitations_expiring":
      return m.attentionExpiring({ count });
    default:
      return undefined;
  }
}
