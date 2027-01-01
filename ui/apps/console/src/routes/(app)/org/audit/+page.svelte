<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's Audit: the records that belong to no workspace (K6), and beside them the
     installation's, which belong to no organization. The address holds the trail and the search. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import type { Snippet } from "svelte";
  import { installationPage, installationRecord, orgPage, orgRecord } from "#lib/audit/queries.ts";
  import Trail from "#lib/audit/Trail.svelte";
  import PairHead from "#lib/frame/PairHead.svelte";
  import * as m from "#lib/i18n/gen/audit.ts";
  import * as trails from "#lib/i18n/gen/audit-trails.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { peopleQuery } from "#lib/people/state.ts";
  import { servicePrincipalsQuery } from "#lib/serviceprincipals/model.ts";
  import { meQuery } from "#lib/session.ts";

  // The two trails hold different records, so a tab opens without the other's search.
  const trail = $derived(page.url.searchParams.get("trail") === "installation" ? "installation" : "organization");

  const me = createQuery(() => meQuery());
  // Only for the names the find box offers: the search works without them.
  const everyone = createQuery(() => peopleQuery());
  const services = createQuery(() => servicePrincipalsQuery());

  const self = $derived(me.data && { id: me.data.id, name: me.data.name });
  const people = $derived(
    [...(everyone.data ?? []), ...(services.data ?? [])]
      .map(({ id, name }) => ({ id, name }))
      .filter((p) => p.id !== self?.id)
      .sort((a, b) => a.name.localeCompare(b.name)),
  );
</script>

{#snippet head(actions: Snippet | undefined)}
  <PairHead
    page="audit"
    side={trail === "installation" ? "installation" : "org"}
    title={m.title()}
    help={trail === "installation" ? trails.installationIntro() : m.orgHelp()}
    unpairedLabel={trails.trailsLabel()}
    {...actions && { actions }}
  >
    {#snippet unpaired()}
      {@const here = resolve("/(app)/org/audit")}
      <a class="k-tab" href={here} aria-current={trail === "organization" ? "page" : undefined}>
        {trails.trailOrganization()}
      </a>
      <a class="k-tab" href="{here}?trail=installation" aria-current={trail === "installation" ? "page" : undefined}>
        {trails.trailInstallation()}
      </a>
    {/snippet}
  </PairHead>
{/snippet}

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

<div class="k-page">
  {#key trail}
    <Trail
      scope={trail === "installation" ? "/install" : "/org"}
      read={trail === "installation" ? installationPage : orgPage}
      readOne={trail === "installation" ? installationRecord : orgRecord}
      path={resolve("/(app)/org/audit")}
      keep={trail === "installation" ? { trail: "installation" } : {}}
      people={trail === "installation" ? undefined : people}
      me={self}
      {head}
    />
  {/key}
</div>
