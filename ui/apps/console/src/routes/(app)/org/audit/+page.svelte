<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's Audit: the records that belong to no workspace (K6). The address holds the search. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { orgPage, orgRecord } from "#lib/audit/queries.ts";
  import Trail from "#lib/audit/Trail.svelte";
  import * as m from "#lib/i18n/gen/audit.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { peopleQuery } from "#lib/people/state.ts";
  import { servicePrincipalsQuery } from "#lib/serviceprincipals/model.ts";
  import { meQuery } from "#lib/session.ts";
  import Icon from "#lib/ui/Icon.svelte";

  const me = createQuery(() => meQuery());
  // Only for the names the Person field offers: the search works without them.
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

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

<div class="k-page">
  <div class="k-page-head">
    <h1>{m.title()}</h1>
    <div class="actions">
      <details class="k-help">
        <summary aria-label={m.helpLabel()}><Icon name="info" small /></summary>
        <p>{m.orgHelp()}</p>
      </details>
    </div>
  </div>
  <Trail scope="/org" read={orgPage} readOne={orgRecord} path={resolve("/(app)/org/audit")} {people} me={self} />
</div>
