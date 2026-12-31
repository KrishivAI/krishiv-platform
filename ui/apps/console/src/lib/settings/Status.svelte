<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What the settings overview says about each page. It shows nothing itself: `lines` goes to the list, which stands
     before this part is loaded. Each line is read by itself. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { agentsQuery } from "#lib/agents/queries.ts";
  import { api, body } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import type { SettingsOf } from "#lib/frame/settings-pages.ts";
  import { REQUEST_EVENTS, requestsWaitingQuery } from "#lib/frame/waits.ts";
  import * as m from "#lib/i18n/gen/settings-overview.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { OVERVIEW_WATCH, overviewQuery } from "#lib/org/overview.ts";
  import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
  import { meQuery } from "#lib/session.ts";
  import { type Line, computesLine } from "#lib/settings/computes-line.ts";
  import { type Lines, systemLine, usageLine } from "#lib/settings/lines.ts";
  import { joined } from "#lib/settings/joined.ts";
  import { methodWord } from "#lib/signin/model.ts";
  import { budgetsQuery, budgetStatusQuery, wholeBudget } from "#lib/usage/budget-queries.ts";
  import { usageKeys } from "#lib/usage/keys.ts";
  import { rangeOf } from "#lib/usage/model.ts";

  let {
    settings,
    shown,
    lines = $bindable(),
  }: { settings: SettingsOf; shown: ReadonlySet<string>; lines: Lines } = $props();

  const ws = $derived(settings.ws ?? "");
  const nf = $derived(new Intl.NumberFormat(locale()));

  const me = createQuery(meQuery);
  const overview = createQuery(() => ({ ...overviewQuery(), enabled: settings.org }));
  const agents = createQuery(() => ({ ...agentsQuery(), enabled: settings.org }));
  const asks = createQuery(() => ({
    ...requestsWaitingQuery(ws, me.data?.id ?? ""),
    enabled: ACCESS_REQUESTS_SERVED && me.isSuccess && ws !== "" && shown.has("people"),
  }));
  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: shown.has("computes") }));
  const budgets = createQuery(() => ({ ...budgetsQuery(ws), enabled: shown.has("usage") }));
  const budget = $derived(wholeBudget(budgets.data));
  const status = createQuery(() => ({ ...budgetStatusQuery(ws, budget?.id ?? ""), enabled: budget !== undefined }));
  // Without a budget for everything, what the month used so far.
  const month = createQuery(() => ({
    queryKey: usageKeys.usage(ws, { overview: "month" }),
    queryFn: async () => {
      const query = { group_by: "day", ...rangeOf("month", Date.now()) };
      return body(await api.GET("/api/v1/w/{ws}/usage", { params: { path: { ws }, query } }));
    },
    enabled: budgets.isSuccess && !budget,
  }));
  $effect(() => getLive()?.watch([...(settings.org ? OVERVIEW_WATCH : []), ...REQUEST_EVENTS]));

  const read = $derived.by((): Lines => {
    const unread: Line = { text: m.notRead() };
    const waiting = asks.data?.count ? m.asks({ count: asks.data.count }) : "";
    const org = overview.data;
    return {
      people: org
        ? { text: joined([m.people({ count: org.people.active }), waiting]) }
        : overview.isError
          ? unread
          : settings.org || !waiting
            ? undefined
            : { text: waiting },
      "service-accounts":
        org && agents.data
          ? {
              text: nf.format(org.people.service_principals + agents.data.filter((a) => a.state === "active").length),
            }
          : overview.isError || agents.isError
            ? unread
            : undefined,
      "sign-in": org ? { text: methodWord(org.sign_in.methods) } : overview.isError ? unread : undefined,
      computes: computes.data ? computesLine(computes.data.items, nf) : computes.isError ? unread : undefined,
      usage:
        budgets.isError || status.isError || month.isError
          ? unread
          : budget
            ? status.data && usageLine(status.data.spent, Date.now(), nf, budget)
            : month.data && usageLine(month.data.totals.core_hours, Date.now(), nf),
      system: org ? systemLine(org.system?.state) : overview.isError ? unread : undefined,
    };
  });
  $effect(() => {
    lines = read;
  });
</script>
