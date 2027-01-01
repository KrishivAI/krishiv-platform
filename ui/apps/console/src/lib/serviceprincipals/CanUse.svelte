<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a service account or an AI agent can use: the way to its access, one row for each workspace where it has a
     role or is a member, also through a team. Access shows members only, so an agent that is none has no link. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/accountpage.ts";
  import { inBoth, placesOf } from "#lib/people/places.ts";
  import { personQuery } from "#lib/people/state.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { servicePrincipalPlacesQuery } from "./roles.ts";

  let {
    who,
    ongiven,
  }: { who: { id: string; name: string; kind: "service_principal" | "agent" }; ongiven: (text: string) => void } =
    $props();

  const giveWindow = () => import("#lib/people/GiveWindow.svelte");
  const id = $props.id();
  const several = $derived(severalWorkspaces() === true);
  const found = createQuery(() => servicePrincipalPlacesQuery(who.id));
  const places = $derived((found.data ?? []).map((f) => f.workspace));
  const me = createQuery(meQuery);
  const mine = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: me.data !== undefined }));
  const teams = createQuery(() => teamsQuery());
  // Data is given where the caller is a member too: elsewhere they find none. A list whose last read failed may be
  // out of date, so nothing is given from it.
  const givePlaces = $derived(
    !found.isError && mine.data && teams.data ? inBoth(places, placesOf(mine.data, teams.data)) : [],
  );
  let giving = $state(false);
</script>

{#if found.data || found.isError}
  <section class="k-part" aria-labelledby="{id}-h">
    <div class="k-part-head">
      <h2 id="{id}-h">{m.canUse()}</h2>
      {#if givePlaces.length > 0}
        <button type="button" class="k-btn k-btn--ghost" onclick={() => (giving = true)}>{m.giveAccess()}</button>
      {/if}
    </div>
    {#if found.data && !found.isError}
      <ul class="k-list k-list--facts" aria-labelledby="{id}-h">
        {#each found.data as { workspace: p, member } (p.id)}
          <ListRow
            icon="folder"
            name={several ? m.canUseIn({ workspace: p.name }) : m.canUseRow()}
            href={member || who.kind !== "agent"
              ? resolve("/(app)/w/[ws]/access/[principal]", { ws: p.name, principal: who.id })
              : undefined}
            line={m.canUseLine()}
          />
        {:else}
          <ListRow icon="folder" name={m.canUseNone()} line={m.canUseNoneLine()} />
        {/each}
      </ul>
    {:else}
      <ErrorState read error={found.error} onRetry={() => found.refetch()} />
    {/if}
  </section>
{/if}

{#if giving}
  <Lazy load={giveWindow}>
    {#snippet children(GiveWindow)}
      <GiveWindow
        {who}
        places={givePlaces}
        ongiven={(name, data) => ongiven(m.given({ name, data }))}
        onclose={() => (giving = false)}
      />
    {/snippet}
  </Lazy>
{/if}
