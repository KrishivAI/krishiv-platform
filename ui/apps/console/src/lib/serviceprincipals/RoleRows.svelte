<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The role of a service account, one row for each workspace: the first row or rows of its page's list. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/accountpage.ts";
  import { adminWorkspaces } from "#lib/people/admin-workspaces.ts";
  import { personQuery } from "#lib/people/state.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { roleOf, servicePrincipalRolesQuery } from "./roles.ts";

  let { who, onsaved }: { who: { id: string; name: string }; onsaved: (text: string) => void } = $props();

  const roleWindow = () => import("#lib/people/RoleWindow.svelte");
  const several = $derived(severalWorkspaces() === true);
  const roles = createQuery(() => servicePrincipalRolesQuery(who.id));
  const me = createQuery(meQuery);
  const mine = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: me.data !== undefined }));
  const teams = createQuery(() => teamsQuery());
  // The workspaces where the viewer may set a role.
  const places = $derived(mine.data && teams.data ? adminWorkspaces(mine.data, teams.data) : []);

  type Row = { id: string; name: string; role: string | undefined };
  const rows = $derived.by(() => {
    if (!roles.data) return [];
    const held: Row[] = roles.data.map((r) => ({ id: r.workspace.id, name: r.workspace.name, role: roleOf(r.roles) }));
    const others = places.filter((p) => !held.some((h) => h.id === p.id));
    return [...held, ...others.map((p): Row => ({ id: p.id, name: p.name, role: undefined }))];
  });
  const line = (role: string | undefined) =>
    role === "admin" ? m.admin() : role === "operator" ? m.operator() : role === "viewer" ? m.viewer() : m.none();

  let at = $state.raw<Row | undefined>();
</script>

{#if roles.isLoadingError}
  <ErrorState read error={roles.error} title={m.rolesFailed()} onRetry={() => roles.refetch()} />
{:else if !roles.data}
  <Loading lines={1} />
{:else}
  <ul class="k-list k-list--facts" aria-label={m.about()}>
    {#each rows as r (r.id)}
      {#snippet change()}
        <button
          type="button"
          class="k-btn k-btn--ghost"
          aria-label={several ? m.changeRoleIn({ workspace: r.name }) : m.changeRole()}
          onclick={() => (at = r)}
        >
          {m.change()}
        </button>
      {/snippet}
      <ListRow
        icon="user"
        name={several ? m.roleIn({ workspace: r.name }) : m.role()}
        line={line(r.role)}
        end={places.some((p) => p.id === r.id) ? change : undefined}
      />
    {:else}
      <ListRow icon="user" name={m.role()} line={m.none()} />
    {/each}
  </ul>
{/if}

{#if at}
  {@const place = at}
  <Lazy load={roleWindow}>
    {#snippet children(RoleWindow)}
      <RoleWindow
        {who}
        {place}
        named={several}
        own={place.role}
        onsaved={(role) =>
          onsaved(
            several
              ? m.roleSavedIn({ name: who.name, workspace: place.name, role })
              : m.roleSaved({ name: who.name, role }),
          )}
        onclose={() => (at = undefined)}
      />
    {/snippet}
  </Lazy>
{/if}
