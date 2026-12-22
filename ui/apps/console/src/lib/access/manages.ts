// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether the caller may manage an object: in its own file, so a page that only asks this does not load the rest of
// the access model and its texts.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

/**
 * Whether the caller may grant and revoke on `object`: `access:explain` of `MANAGE` about the caller itself (no
 * principal, so it is read and not recorded). A refusal or a failure reads as no: the server decides each change anyway.
 */
export const managesQuery = (ws: string, object: string) => ({
  queryKey: keys.manages(ws, object),
  queryFn: async () =>
    body(
      await api.POST("/api/v1/w/{ws}/access:explain", { params: { path: { ws } }, body: { verb: "MANAGE", object } }),
    ).allowed,
  enabled: object !== "",
});
