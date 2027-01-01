<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One budget of the list on the Usage page: what it allows, what is used of it, and what it does then. Only one that
     needs a look has colour. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/budgets.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { joined } from "#lib/settings/joined.ts";
  import type { IconName } from "#lib/ui/icons.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { type Budget, budgetStatusQuery, standing } from "./budget-queries.ts";
  import { amountText, aMonth, incompleteText, scopeName, scopeText, spentText } from "./budgets.ts";

  let { ws, budget: b }: { ws: string; budget: Budget } = $props();

  const status = createQuery(() => budgetStatusQuery(ws, b.id));
  const nf = $derived(new Intl.NumberFormat(locale()));
  const day = $derived(new Intl.DateTimeFormat(locale(), { day: "numeric", month: "long", timeZone: "UTC" }));
  const ICONS: Record<Budget["scope"]["kind"], IconName> = {
    workspace: "usage",
    team: "users",
    compute: "cpu",
    job: "jobs",
    tag: "folder",
  };

  /** What is wrong, if anything: the line then says that and not the amount. */
  const wrong = $derived.by((): { text: string; tone: "err" | "warn" } | undefined => {
    if (b.scope_state === "deleted") return { text: m.deletedNote(), tone: "warn" };
    if (b.scope_state === "not_declared") return { text: m.undeclaredNote(), tone: "warn" };
    const s = status.data;
    if (!s) return status.isError ? { text: m.unread(), tone: "warn" } : undefined;
    const how = standing(b, s);
    if (how === "incomplete") return { text: incompleteText(s, new Intl.ListFormat(locale())), tone: "warn" };
    if (how === "over") {
      const used = { spent: nf.format(s.spent ?? 0), amount: amountText(b.amount, b.unit, nf) };
      return { text: s.stopping_since ? m.usedUpStopping(used) : m.usedUp(used), tone: "err" };
    }
    if (how !== "heading") return undefined;
    const on = s.forecast_date;
    return { text: on ? m.headingOn({ day: day.format(new Date(on)) }) : m.heading(), tone: "warn" };
  });
  const used = $derived(status.data?.spent == null ? "" : m.used({ n: spentText(status.data.spent, b.unit, nf) }));
  const line = $derived(
    wrong?.text ??
      joined([[scopeName(b) ?? ws, scopeText(b)].includes(b.name) ? "" : scopeText(b), aMonth(b, nf), used]),
  );
  const end = $derived.by(() => {
    if (b.on_exceeded === "cancel_queries") return m.endStops();
    const percent = String(Math.min(...b.thresholds));
    return b.thresholds.length > 1 ? m.alertsFrom({ percent }) : m.alertsAt({ percent });
  });
</script>

<ListRow
  icon={ICONS[b.scope.kind]}
  tone={wrong?.tone}
  name={b.name}
  href={resolve("/(app)/w/[ws]/usage/budgets/[budget]", { ws, budget: b.id })}
  {line}
  {end}
/>
