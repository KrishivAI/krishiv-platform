<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A dashboard's History: the shared panel with the dashboard's calls and its own words for what changed. -->
<script lang="ts">
  import { api, body, ifMatch } from "#lib/api/client.ts";
  import Panel from "#lib/history/History.svelte";
  import { stepsOf, type HistoryCalls } from "#lib/history/model.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import type { Dashboard } from "./document.ts";
  import { dashboardsKey } from "./queries.ts";

  let {
    id,
    ws,
    dashboard,
    version,
    opened,
    mayRestore,
    d,
    onOpen,
    onSaved,
    onClose,
  }: {
    id: string;
    ws: string;
    dashboard: string;
    version: number;
    opened: number | undefined;
    mayRestore: boolean;
    d: Dashboard;
    onOpen: (number: number | undefined) => void;
    onSaved: () => Promise<unknown>;
    onClose: () => void;
  } = $props();

  const path = $derived({ ws, dashboard });
  const calls: HistoryCalls = {
    versions: async (token) =>
      body(
        await api.GET("/api/v1/w/{ws}/dashboards/{dashboard}/versions", {
          params: { path, query: { page_size: 10, ...(token ? { page_token: token } : {}) } },
        }),
      ),
    diff: async (from, to) =>
      body(
        await api.GET("/api/v1/w/{ws}/dashboards/{dashboard}/diff", {
          params: { path, query: { from: String(from), to: String(to) } },
        }),
      ),
    restore: async (number, at) =>
      body(
        await api.POST("/api/v1/w/{ws}/dashboards/{dashboard}:restore", {
          params: { path },
          // The route takes `If-Match`, though its OpenAPI entry does not list the header.
          headers: ifMatch(at),
          body: { number },
        }),
      ),
  };

  /** A panel by its title, when the dashboard still has it; a filter by its name; the rest by the document's names. */
  function nameOf(changed: string): string {
    const [list, item, ...rest] = stepsOf(changed);
    const field = rest.join(".");
    if (list === "panels" && item !== undefined) {
      const name = d.panels.find((p) => p.id === item)?.title || item;
      return field ? m.changedPanelField({ name, field }) : m.changedPanel({ name });
    }
    if (list === "variables" && item !== undefined) {
      return field ? m.changedFilterField({ name: item, field }) : m.changedFilter({ name: item });
    }
    if (list === "panels") return m.changedPanels();
    if (list === "variables") return m.changedFilters();
    return stepsOf(changed).join(".");
  }
</script>

<Panel
  {id}
  objectKey={[...dashboardsKey(ws), dashboard]}
  {version}
  {opened}
  {mayRestore}
  {calls}
  {nameOf}
  {onOpen}
  {onSaved}
  {onClose}
/>
