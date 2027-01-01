<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How an AI agent signs in: its credentials, two at most, each with a secret that is shown once. Mount it anew for
     each agent. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { CREDENTIALS_MAX, refusalText } from "#lib/agents/model.ts";
  import { type Agent, type AgentCredential, agentCredentialsQuery, type NewCredential } from "#lib/agents/queries.ts";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as ways from "#lib/i18n/gen/accountways.ts";
  import * as m from "#lib/i18n/gen/agents.ts";
  import * as keyText from "#lib/i18n/gen/agentkeys.ts";
  import * as tk from "#lib/i18n/gen/tokens.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { momentText } from "#lib/moment.ts";
  import CopyLink from "#lib/people/CopyLink.svelte";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import { dayText } from "#lib/day.ts";
  import { joined } from "#lib/settings/joined.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { defaultLifetime, lifetimeChoices } from "#lib/tokens/model.ts";
  import { SOON_DAYS } from "#lib/tokens/sources.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";

  let { agent, now }: { agent: Agent; now: number } = $props();
  const id = $props.id();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const list = createQuery(() => agentCredentialsQuery(agent.id));
  const items = $derived(list.data ?? []);
  const full = $derived(items.length >= CREDENTIALS_MAX);

  const max = $derived(me.data?.max_token_lifetime_days ?? 365);
  const choices = $derived(lifetimeChoices(max));
  const lifetimeLabel = (d: number | null) => (d === null ? tk.orgLongest() : tk.days({ count: d }));
  const day = (iso: string) => dayText(iso, now, locale(), timeZone());
  const line = (c: AgentCredential) =>
    joined([
      !c.expires_at
        ? ways.worksAlways()
        : Date.parse(c.expires_at) <= now
          ? ways.ended({ date: day(c.expires_at) })
          : ways.worksUntil({ date: day(c.expires_at) }),
      c.last_used_at ? ways.usedWhen({ when: momentText(c.last_used_at, now) }) : ways.notUsed(),
    ]);
  const soon = (c: AgentCredential) => !!c.expires_at && Date.parse(c.expires_at) - now < SOON_DAYS * 86_400_000;

  const refresh = () => client.invalidateQueries({ queryKey: keys.agentCredentials(agent.id) });

  let formOpen = $state(false);
  let days = $state<number | null>(null);
  let made = $state.raw<NewCredential | undefined>();
  let secretOpen = $state(false);

  const create = createMutation(() => ({
    ...SECRET,
    mutationFn: async (life: number | null) =>
      body(
        await api.POST("/api/v1/org/agents/{agent}/credentials", {
          params: { path: { agent: agent.id } },
          body: life === null ? {} : { expires_at: new Date(Date.now() + life * 86_400_000).toISOString() },
        }),
      ),
    onSuccess(answer: NewCredential) {
      made = answer;
      formOpen = false;
      secretOpen = true;
      create.reset();
    },
    onError(error: unknown) {
      // The organization's longest life may have been lowered since it was read.
      if (error instanceof ApiError && error.status === 400)
        void client.invalidateQueries({ queryKey: keys.me(), exact: true });
    },
    onSettled: refresh,
  }));

  $effect(() => {
    if (formOpen && !choices.includes(days)) days = defaultLifetime(max);
  });

  function openForm() {
    made = undefined;
    deleted = "";
    create.reset();
    days = defaultLifetime(max);
    formOpen = true;
  }

  let deleting = $state<AgentCredential | undefined>();
  let deleteOpen = $state(false);
  let deleted = $state("");
  const remove = createMutation(() => ({
    mutationFn: async (one: AgentCredential) => {
      await api.DELETE("/api/v1/org/agents/{agent}/credentials/{credential}", {
        params: { path: { agent: agent.id, credential: one.id } },
      });
    },
    onMutate: () => {
      deleted = "";
    },
    onSuccess(_: void, one: AgentCredential) {
      deleted = one.client_id;
      if (made?.id === one.id) made = undefined;
    },
    onSettled: () => {
      deleteOpen = false;
      return refresh();
    },
  }));
</script>

{#snippet start()}
  <button type="button" class="k-btn k-btn--ghost" disabled={!me.data} onclick={openForm}>
    {keyText.newCredential()}
  </button>
{/snippet}

<section class="k-part" aria-labelledby="{id}-h">
  <div class="k-part-head">
    <h2 id="{id}-h">{ways.signsIn()}</h2>
    {#if items.length > 0 && !full}{@render start()}{/if}
  </div>
  {#if deleted}
    <div class="k-callout k-callout--plain" role="status">
      <Icon name="check" />{keyText.credentialDeleted({ id: deleted })}
    </div>
  {/if}
  {#if remove.isError}
    <ErrorState error={remove.error} title={keyText.credentialDeleteFailed({ reason: refusalText(remove.error) })} />
  {/if}
  {#if list.isPending}
    <Loading lines={2} />
  {:else if list.isLoadingError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else}
    <ul class="k-list k-list--facts" aria-labelledby="{id}-h">
      {#each items as c (c.id)}
        {#snippet end()}
          <MoreMenu name={c.client_id}>
            {#snippet items(close)}
              <button
                type="button"
                role="menuitem"
                class="danger"
                disabled={remove.isPending}
                onclick={() => {
                  close();
                  deleting = c;
                  remove.reset();
                  deleteOpen = true;
                }}
              >
                {keyText.credentialDelete()}
              </button>
            {/snippet}
          </MoreMenu>
        {/snippet}
        <ListRow
          icon="key"
          name={ways.credential({ id: c.client_id })}
          line={line(c)}
          tone={soon(c) ? "warn" : undefined}
          {end}
        />
      {:else}
        <ListRow icon="key" name={keyText.noCredentials()} line={keyText.noCredentialsBody()} end={start} />
      {/each}
    </ul>
    {#if full}<p class="muted">{m.credentialLimit({ count: items.length })}</p>{/if}
  {/if}
</section>

<FormDialog
  bind:open={formOpen}
  title={keyText.newCredential()}
  action={create.isPending ? keyText.creating() : keyText.credentialCreate()}
  busy={create.isPending}
  onsubmit={() => create.mutate(days)}
>
  {#snippet notice()}
    {#if create.isError}
      <ErrorState error={create.error} title={keyText.credentialFailed({ reason: refusalText(create.error) })} />
    {/if}
  {/snippet}
  <Field label={keyText.credentialLifetime()} help={keyText.credentialMax({ count: max })}>
    {#snippet control(at)}
      <div class="k-select-wrap">
        <select {...at} class="k-select" bind:value={days}>
          {#each choices as d (d)}<option value={d}>{lifetimeLabel(d)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </div>
    {/snippet}
  </Field>
</FormDialog>

<!-- Closing it drops the secret. -->
<FormDialog
  bind:open={secretOpen}
  look="small"
  quiet
  other={null}
  title={keyText.newCredential()}
  action={keyText.done()}
  onsubmit={() => (secretOpen = false)}
  onclose={() => (made = undefined)}
>
  {#if made}
    <p>{keyText.credentialMade()}</p>
    <div class="k-field">
      <span class="k-label">{keyText.clientId()}</span><CopyLink url={made.client_id} label={keyText.clientId()} />
    </div>
    <div class="k-field">
      <span class="k-label">{keyText.clientSecret()}</span><CopyLink
        url={made.client_secret}
        label={keyText.clientSecret()}
        main
      />
    </div>
  {/if}
</FormDialog>

<Confirm
  bind:open={deleteOpen}
  title={keyText.credentialDeleteTitle()}
  action={keyText.credentialDelete()}
  danger
  busy={remove.isPending}
  onconfirm={() => deleting && remove.mutate(deleting)}
>
  <p>{keyText.credentialDeleteBody({ id: deleting?.client_id ?? "" })}</p>
</Confirm>
