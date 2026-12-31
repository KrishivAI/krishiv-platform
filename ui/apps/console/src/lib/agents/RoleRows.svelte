<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Where an AI agent is let in. It can only be a Viewer, so the choice is in or out. Mount it anew for each agent. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/accountpage.ts";
  import { adminWorkspaces } from "#lib/people/admin-workspaces.ts";
  import { personQuery } from "#lib/people/state.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import { servicePrincipalRolesQuery } from "#lib/serviceprincipals/roles.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import ListRow from "#lib/ui/ListRow.svelte";

  let { who, onsaved }: { who: { id: string; name: string }; onsaved: (text: string) => void } = $props();

  type Place = { id: string; name: string };
  const client = useQueryClient();
  const several = $derived(severalWorkspaces() === true);
  const roles = createQuery(() => servicePrincipalRolesQuery(who.id));
  const me = createQuery(meQuery);
  const mine = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: me.data !== undefined }));
  const teams = createQuery(() => teamsQuery());
  const places = $derived(mine.data && teams.data ? adminWorkspaces(mine.data, teams.data) : []);
  const rows = $derived.by(() => {
    if (!roles.data) return [];
    const held = roles.data.map((r) => ({ id: r.workspace.id, name: r.workspace.name, has: true }));
    return [
      ...held,
      ...places.filter((p) => !held.some((h) => h.id === p.id)).map((p) => ({ id: p.id, name: p.name, has: false })),
    ];
  });

  const move = createMutation(() => ({
    mutationFn: async ({ place, in: into }: { place: Place; in: boolean }) => {
      if (into)
        body(await api.POST("/api/v1/w/{ws}/agents", { params: { path: { ws: place.id } }, body: { agent: who.id } }));
      else await api.DELETE("/api/v1/w/{ws}/agents/{agent}", { params: { path: { ws: place.id, agent: who.id } } });
    },
    onSuccess: (_, { place, in: into }) =>
      onsaved((into ? m.letInDone : m.takenOut)({ name: who.name, workspace: place.name })),
    onSettled: (_, __, { place }) =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
        ...[place.id, place.name].flatMap((at) => [
          client.invalidateQueries({ queryKey: keys.accessMembers(at) }),
          client.invalidateQueries({ queryKey: keys.accessRoles(at) }),
          client.invalidateQueries({ queryKey: keys.grantAll(at) }),
        ]),
      ]),
  }));

  // The one asked about stays while the dialog closes.
  let out = $state.raw<Place | undefined>();
  let askOpen = $state(false);
  const confirm = () => import("#lib/computes/Confirm.svelte");
</script>

{#if move.isError}
  <ErrorState error={move.error} title={(move.variables?.in ? m.letInFailed : m.takeOutFailed)({ name: who.name })} />
{/if}
{#if roles.isLoadingError}
  <ErrorState read error={roles.error} title={m.rolesFailed()} onRetry={() => roles.refetch()} />
{:else if !roles.data}
  <Loading lines={1} />
{:else}
  <ul class="k-list k-list--facts" aria-label={m.about()}>
    {#each rows as r (r.id)}
      {#snippet act()}
        <button
          type="button"
          class="k-btn k-btn--ghost"
          aria-label={several ? (r.has ? m.takeOutOf : m.letInTo)({ workspace: r.name }) : undefined}
          disabled={move.isPending}
          onclick={() => {
            if (!r.has) return move.mutate({ place: r, in: true });
            move.reset();
            out = r;
            askOpen = true;
          }}
        >
          {r.has ? m.takeOut() : m.letIn()}
        </button>
      {/snippet}
      <ListRow
        icon="user"
        name={several ? m.roleIn({ workspace: r.name }) : m.role()}
        line={r.has ? m.viewer() : m.none()}
        end={places.some((p) => p.id === r.id) ? act : undefined}
      />
    {:else}
      <ListRow icon="user" name={m.role()} line={m.none()} />
    {/each}
  </ul>
{/if}

{#if out}
  <Lazy load={confirm}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={askOpen}
        title={m.takeOutTitle({ name: who.name, workspace: out?.name ?? "" })}
        action={m.takeOut()}
        danger
        onconfirm={() => {
          askOpen = false;
          if (out) move.mutate({ place: out, in: false });
        }}
      >
        <p>{m.takeOutBody()}</p>
      </Confirm>
    {/snippet}
  </Lazy>{/if}
