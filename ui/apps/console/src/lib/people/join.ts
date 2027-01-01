// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { ApiError, api, body } from "#lib/api/client.ts";

/** Makes a person, a team or a service account a member of a workspace. One that is a member already stays one. */
export async function join(ws: string, principal: string): Promise<void> {
  try {
    body(await api.POST("/api/v1/w/{ws}/members", { params: { path: { ws } }, body: { principal } }));
  } catch (error) {
    if (!(error instanceof ApiError && error.errorClass === "KRISHIV_WORKSPACE_MEMBER_EXISTS")) throw error;
  }
}
