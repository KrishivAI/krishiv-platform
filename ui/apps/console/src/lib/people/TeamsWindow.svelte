<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The teams somebody is in: every team of the organization, ticked where they are. Each change is a request of its own;
     one that is refused is named and stays to try again. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/personchange.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import "./give.css";

  let {
    who,
    member,
    onsaved,
    onclose,
  }: {
    who: { id: string; name: string };
    /** The teams they are in. */
    member: readonly { id: string }[];
    onsaved: () => void;
    onclose: () => void;
  } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const teams = createQuery(() => teamsQuery());
  let open = $state(true);
  // What the server holds, as far as this window knows: a change that was made is not sent again.
  let held = $state.raw<readonly string[]>(untrack(() => member.map((t) => t.id)));
  let chosen = $state<string[]>(untrack(() => member.map((t) => t.id)));
  const changes = $derived((teams.data ?? []).filter((t) => chosen.includes(t.id) !== held.includes(t.id)));
  let refused = $state.raw<string[]>([]);

  const save = createMutation(() => ({
    mutationFn: async (all: { id: string; name: string; add: boolean }[]) => {
      const bad: string[] = [];
      for (const team of all) {
        try {
          if (team.add)
            body(
              await api.POST("/api/v1/org/teams/{team}/members", {
                params: { path: { team: team.id } },
                body: { principal: who.id },
              }),
            );
          else
            await api.DELETE("/api/v1/org/teams/{team}/members/{principal}", {
              params: { path: { team: team.id, principal: who.id } },
            });
          held = team.add ? [...held, team.id] : held.filter((t) => t !== team.id);
        } catch (e) {
          const words = { team: team.name, reason: e instanceof ApiError ? e.message : String(e) };
          bad.push(team.add ? m.notAdded(words) : m.notRemoved(words));
        }
      }
      return bad;
    },
    onMutate: () => {
      refused = [];
    },
    onSuccess: (bad) => {
      refused = bad;
      if (bad.length > 0) return;
      onsaved();
      open = false;
    },
    onSettled: () =>
      Promise.all(
        [keys.teamAll(), keys.teamMemberAll(), keys.personAll()].map((queryKey) =>
          client.invalidateQueries({ queryKey }),
        ),
      ),
  }));
</script>

<FormDialog
  bind:open
  look="window"
  title={m.teamsTitle({ name: who.name })}
  action={m.save()}
  busy={save.isPending || !teams.data}
  onsubmit={() => {
    if (changes.length === 0) open = false;
    else save.mutate(changes.map((t) => ({ id: t.id, name: t.name, add: chosen.includes(t.id) })));
  }}
  {onclose}
>
  {#if teams.isLoadingError}
    <ErrorState read error={teams.error} onRetry={() => teams.refetch()} />
  {:else if !teams.data}
    <Loading lines={3} />
  {:else if teams.data.length === 0}
    <p>{m.teamsNone()}</p>
  {:else}
    <div class="k-field" role="group" aria-labelledby="{id}-h">
      <span class="k-label" id="{id}-h">{m.teams()}</span>
      <div class="g-checks">
        {#each teams.data as t (t.id)}
          <label class="k-check"><input type="checkbox" value={t.id} bind:group={chosen} />{t.name}</label>
        {/each}
      </div>
      <p class="help">{m.teamsLine()}</p>
    </div>
  {/if}
  {#snippet notice()}
    {#if refused.length > 0}
      <div class="k-callout k-callout--err" role="alert">
        <Icon name="err" />
        <ul class="g-lines">
          {#each refused as text (text)}<li>{text}</li>{/each}
        </ul>
      </div>
    {/if}
  {/snippet}
</FormDialog>
