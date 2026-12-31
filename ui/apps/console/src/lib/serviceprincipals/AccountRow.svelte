<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One service account in the list. How it signs in is read per account, so only once its row is on the screen. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/serviceaccounts.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { serviceTokens } from "#lib/tokens/sources.ts";
  import { providerName, ruleName, trustRulesQuery } from "#lib/trustrules/rules.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { waysLine } from "./ways.ts";
  import { dayText } from "#lib/day.ts";

  let {
    account,
    role,
    now,
  }: { account: components["schemas"]["ServicePrincipal"]; role?: string | undefined; now: number } = $props();

  let seen = $state(false);
  const enabled = $derived(seen && !account.deactivated);
  const tokens = createQuery(() => ({ ...serviceTokens(account.id).query, enabled }));
  const rules = createQuery(() => ({ ...trustRulesQuery(account.id), enabled }));
  const failed = $derived(tokens.isLoadingError || rules.isLoadingError);
  const ways = $derived(
    tokens.data && rules.data
      ? waysLine(
          tokens.data,
          rules.data.map((r) => ({ name: ruleName(r), system: providerName(r.provider), expires_at: r.expires_at })),
          now,
          (iso) => dayText(iso, now, locale(), timeZone()),
        )
      : undefined,
  );

  const whenSeen = (el: HTMLElement) => {
    const watch = new IntersectionObserver(
      (entries) => {
        if (!entries.some((e) => e.isIntersecting)) return;
        seen = true;
        watch.disconnect();
      },
      { rootMargin: "200px" },
    );
    watch.observe(el);
    return () => watch.disconnect();
  };
</script>

{#snippet line()}
  <span {@attach whenSeen}>
    {account.deactivated ? m.suspended() : failed ? m.waysFailed() : (ways?.text ?? "\u00a0")}
  </span>
{/snippet}

<ListRow
  icon={ways?.icon ?? "key"}
  tone={account.deactivated || failed ? "warn" : ways?.tone}
  name={account.name}
  href={resolve("/(app)/org/service-principals/[service_principal]", { service_principal: account.id })}
  {line}
  end={role}
/>
