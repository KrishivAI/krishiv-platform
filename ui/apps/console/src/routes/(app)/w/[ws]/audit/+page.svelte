<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Audit log: who did what in this workspace (K6). The address holds the search, so a link shows the same one. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import type { Snippet } from "svelte";
  import { membersQuery } from "#lib/access/members.ts";
  import { workspacePage, workspaceRecord } from "#lib/audit/queries.ts";
  import Trail from "#lib/audit/Trail.svelte";
  import PairHead from "#lib/frame/PairHead.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/audit.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";

  const ws = $derived(page.params.ws ?? "");
  const me = createQuery(() => meQuery());
  // Only for the names the find box offers: the search works without them.
  const members = createQuery(() => membersQuery(ws));
  const caps = createQuery(() => capabilitiesQuery(ws));

  const self = $derived(me.data && { id: me.data.id, name: me.data.name });
  const everyone = $derived((members.data ?? []).map((p) => ({ id: p.principal.id, name: p.name })));
  const isPerson = (id: string) => /^(usr|sp)_/.test(id);
  const people = $derived(
    everyone.filter((p) => p.id !== self?.id && isPerson(p.id)).sort((a, b) => a.name.localeCompare(b.name)),
  );
  const teams = $derived(everyone.filter((p) => !isPerson(p.id)));
  const mayOpenAccess = $derived(caps.data?.menu.includes("access") ?? false);
  const personHref = (id: string) =>
    mayOpenAccess && isPerson(id) ? resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: id }) : undefined;
  const accessHref = (person: string, object: string) => {
    const to = personHref(person);
    return to && `${to}?object=${encodeURIComponent(object)}`;
  };
</script>

{#snippet head(actions: Snippet | undefined)}
  <PairHead page="audit" side="workspace" title={m.title()} help={m.help()} {...actions && { actions }} />
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>

<div class="k-page">
  {#key ws}
    <Trail
      scope={ws}
      read={workspacePage(ws)}
      readOne={workspaceRecord(ws)}
      path={resolve("/(app)/w/[ws]/audit", { ws })}
      {people}
      {teams}
      me={self}
      {ws}
      {personHref}
      {accessHref}
      {head}
    />
  {/key}
</div>
