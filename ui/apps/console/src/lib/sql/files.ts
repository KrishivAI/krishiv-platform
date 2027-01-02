// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Reads a file of My files as text: a ticket for one file from `POST …/tickets` (kind `files`), then the data plane's
// small-file path on the console's origin with that ticket and no cookie.
import { api, body } from "#lib/api/client.ts";
import { dataPlane } from "#lib/api/data-plane.ts";
import { MY_FILES } from "#lib/files/places.ts";

/** A file of My files as text. */
export async function readFile(ws: string, path: string): Promise<string> {
  const t = body(
    await api.POST("/api/v1/w/{ws}/tickets", {
      params: { path: { ws } },
      body: { kind: "files", volume: MY_FILES, path, mode: "read" },
    }),
  );
  const res = await dataPlane(t.url, t.ticket, { method: "GET", headers: { Accept: "text/plain" } });
  return res.text();
}
