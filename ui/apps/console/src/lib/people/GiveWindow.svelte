<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Give access: who, to what, how far and until when, and what they get by it. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { kindWord } from "#lib/access/members.ts";
  import { PICKER_LIMIT } from "#lib/access/model.ts";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/giveaccess.ts";
  import { keys } from "#lib/query.ts";
  import { shareKeys } from "#lib/share/keys.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Combo from "#lib/ui/Combo.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import DataFields from "./DataFields.svelte";
  import { giveData, type Gift } from "./give.ts";

  type Who = { id: string; name: string; kind: string };

  let {
    who,
    places,
    ongiven,
    onclose,
  }: {
    /** Whose page it was opened from; another one can be chosen. */
    who?: Who;
    /** The workspaces whose data can be given; more than one are chosen from. */
    places: readonly { id: string; name: string }[];
    ongiven: (name: string, data: string) => void;
    onclose: () => void;
  } = $props();

  const client = useQueryClient();
  let open = $state(true);
  let picked = $state.raw<Who | undefined>(untrack(() => who));
  let named = $state(untrack(() => who?.name ?? ""));
  let where = $state(untrack(() => places[0]?.id ?? ""));
  /** Somebody picked from one workspace need not be in another; whose page it is, is in all of `places`. */
  function moveTo(place: string) {
    where = place;
    if (picked?.id === who?.id && picked) return;
    picked = who;
    named = who?.name ?? "";
  }
  let gift = $state.raw<Gift>();
  let ready = $state(false);
  let sent = $state(false);

  async function find(q: string) {
    // A read that is tried again still asks the workspace it was for, whatever is chosen by then.
    const ws = where;
    const items = await client.fetchQuery({
      queryKey: shareKeys.search(ws, q),
      queryFn: async () =>
        body(await api.GET("/api/v1/w/{ws}/principals", { params: { path: { ws }, query: { q } } })).items,
    });
    return { items, more: items.length >= PICKER_LIMIT };
  }

  const give = createMutation(() => ({
    mutationFn: ({ to, gift, ws }: { to: Who; gift: Gift; ws: string }) => giveData(client, ws, gift, to.id),
    onSuccess: (_, { to, gift }) => {
      ongiven(to.name, gift.target.name);
      open = false;
    },
    onSettled: (_data, _error, { ws }) =>
      Promise.all(
        places
          .filter((p) => p.id === ws)
          .flatMap((p) => [p.id, p.name])
          .map((at) => client.invalidateQueries({ queryKey: keys.grantAll(at) })),
      ),
  }));
</script>

<FormDialog
  bind:open
  look="window"
  title={m.title()}
  action={m.give()}
  busy={give.isPending}
  onsubmit={() => {
    sent = true;
    if (picked && gift && ready) give.mutate({ to: picked, gift, ws: where });
  }}
  {onclose}
>
  <!-- Each workspace finds its own people: what another one found goes with its list. -->
  {#key where}
    <Combo
      label={m.who()}
      placeholder={m.whoPlaceholder()}
      bind:picked
      bind:text={named}
      error={sent && !picked ? m.pickWho() : undefined}
      {find}
      word={(p) => kindWord(p.kind)}
    />
  {/key}
  {#if places.length > 1}
    <Field label={m.where()}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} bind:value={() => where, moveTo}>
            {#each places as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
  {/if}
  <DataFields ws={where} bind:gift bind:ready needed {sent} agent={picked?.kind === "agent"} grantee={picked?.id} />
  {#snippet notice()}{#if give.isError}<ErrorState error={give.error} />{/if}{/snippet}
</FormDialog>
