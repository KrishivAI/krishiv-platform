// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which queries a dashboard's run made. The run answers with its statements; the query history names a statement only
// until its rows go, an hour later, and keeps the query's own id. So the history is read soon after the run, also when
// the person has left the page: Home then knows these queries on every later visit.
import { api, body } from "#lib/api/client.ts";
import { rememberDashboardRuns } from "#lib/prefs.ts";

/** How long to wait before each read: a query is in the history once its compute has reported it. */
const WAITS = [5_000, 25_000, 60_000];
const pause = (ms: number) => new Promise<void>((go) => setTimeout(go, ms));

export async function followRuns(
  ws: string,
  statements: readonly string[],
  wait: (ms: number) => Promise<void> = pause,
): Promise<void> {
  const left = new Set(statements);
  for (const ms of WAITS) {
    if (left.size === 0) return;
    await wait(ms);
    try {
      const me = body(await api.GET("/api/v1/me")).id;
      const { items } = body(
        await api.GET("/api/v1/w/{ws}/queries", { params: { path: { ws }, query: { person: me, page_size: 50 } } }),
      );
      const made = items.filter((q) => left.has(q.statement_id ?? ""));
      rememberDashboardRuns(made.map((q) => q.id));
      for (const q of made) left.delete(q.statement_id ?? "");
    } catch {
      // Nobody asked for this read, so nothing says that it failed; the next one may work.
    }
  }
}
