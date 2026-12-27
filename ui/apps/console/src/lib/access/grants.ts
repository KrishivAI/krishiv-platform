// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One grant to write: what the grant dialog, the end of a row and a removal send, and the row an answer has for it.
import { api, body } from "#lib/api/client.ts";
import type { ObjectGrants } from "./model.ts";

/** A change, with the object it was asked on: a write that waits keeps it, whatever the page shows by then. */
export type Change = {
  ws: string;
  object: string;
  grantee: string;
  name: string;
  verb: string;
  kind: string;
};
/** An end to set with a change; `null` takes it away, none leaves the row's as it is. */
export type Ending = Change & { end?: string | null };

export const changeBody = ({ object, grantee, verb, kind }: Change) => ({
  object,
  grantee,
  verbs: [verb],
  ...(verb === "CREATE" ? { kind } : {}),
});

export const writeGrant = async ({ end, ...c }: Ending) =>
  body(
    await api.POST("/api/v1/w/{ws}/grants", {
      params: { path: { ws: c.ws } },
      body: { ...changeBody(c), ...(end === undefined ? {} : { expires_at: end }) },
    }),
  );

export const directRow = (there: ObjectGrants | undefined, c: Change) =>
  there?.items.find(
    (g) => g.source === "direct" && g.grantee.id === c.grantee && g.verb === c.verb && g.kind === c.kind,
  );
