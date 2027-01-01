<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One proposal: the exact change before the agent's own words, the answer to it, and how it ended. Approving runs
     the change as the person who approves, so it is offered only while the whole payload is on the page. -->
<script lang="ts">
  import "#lib/approvals/approvals.css";
  import "#lib/frame/row-details.css";
  import { afterNavigate } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import {
    endingOf,
    newest,
    operationWords,
    payloadText,
    plainText,
    refusal,
    stateAt,
    whoText,
  } from "#lib/approvals/model.ts";
  import { PROPOSAL_EVENTS, accept, proposalQuery, proposalsKey, reject } from "#lib/approvals/queries.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { capital } from "#lib/format.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/approvals.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const client = useQueryClient();
  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.proposal ?? "");
  const proposal = createQuery(() => proposalQuery(ws, id));
  const me = createQuery(() => meQuery());
  $effect(() => getLive()?.watch(PROPOSAL_EVENTS));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 15_000);
    return () => clearInterval(timer);
  });

  // The window and the answer belong to the proposal they were opened on: Back and Forward change the proposal under
  // the same page, and neither follows to the next one. The window does not open again on the way back either.
  type Decision = { ws: string; id: string; yes: boolean };
  const here = (d: { ws: string; id: string } | undefined) => d?.ws === ws && d.id === id;
  let asking = $state.raw<{ ws: string; id: string } | undefined>();
  afterNavigate(() => (asking = undefined));

  const decide = createMutation(() => ({
    mutationFn: (d: Decision) => (d.yes ? accept(d.ws, d.id) : reject(d.ws, d.id)),
    // Either way the state moved, or may have: the page and the lists are read again before a second try.
    onSettled: async (_data, _error, d: Decision) => {
      await client.invalidateQueries({ queryKey: proposalsKey(d.ws) });
      if (asking?.ws === d.ws && asking.id === d.id) asking = undefined;
    },
  }));
  /** Set at once: `isPending` turns true a moment later, and a double click would answer twice. */
  let sending = false;
  function send(yes: boolean) {
    if (sending) return;
    sending = true;
    decide.mutate({ ws, id, yes }, { onSettled: () => (sending = false) });
  }

  const read = $derived(proposal.data);
  const missing = $derived(proposal.error instanceof ApiError && proposal.error.status === 404);
  const last = $derived(here(decide.variables) && !decide.isPending);
  const p = $derived(read && { ...read, ...newest(last ? decide.data : undefined, read) });
  const status = $derived(p ? stateAt(p, now) : "");
  const ending = $derived(p && endingOf(status, p.decided_by, me.data?.id));
  const payload = $derived(read ? payloadText(read.payload) : undefined);
  const why = $derived(last && decide.isError ? refusal(decide.error) : undefined);
  const title = $derived(p && !missing ? capital(operationWords(p.target)) : m.one());
  const at = (iso: string) => nameText(iso, now, locale());
  const back = $derived({ href: `${resolve("/(app)/w/[ws]/access", { ws })}?tab=requests`, label: m.title() });
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>

{#snippet actions()}
  <button class="k-btn" type="button" disabled={decide.isPending} onclick={() => send(false)}>{m.decline()}</button>
  {#if payload !== undefined}
    <button
      class="k-btn k-btn--primary"
      type="button"
      disabled={decide.isPending}
      onclick={() => (asking = { ws, id })}
    >
      {m.accept()}
    </button>
  {/if}
{/snippet}

{#snippet support()}
  {#if p}
    <details>
      <summary>{m.support()}</summary>
      <p>{m.supportOperation({ target: plainText(p.target) })}</p>
      <p>{m.supportNeeds({ verb: p.verb, type: p.object_type, id: plainText(p.object_id) })}</p>
      {#if p.decided_by}<p>{m.supportBy({ id: p.decided_by.id })}</p>{/if}
      {#if p.error_class}<p>{m.supportError({ error: p.error_class })}</p>{/if}
    </details>
  {/if}
{/snippet}

<div class="k-page k-measure">
  <PageHead {title} {back} bar actions={status === "open" && !missing ? actions : undefined} />
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search" />
  {:else if proposal.isError && !p}
    <ErrorState read error={proposal.error} onRetry={() => proposal.refetch()} />
  {:else if !p}
    <Loading lines={6} />
  {:else}
    {#if why}<ErrorState error={decide.error} {...why} details={m.support()} heading={2} />{/if}
    <div role="status">
      {#if ending}
        <div class="k-error ap-{ending.tone}">
          <Icon name={ending.icon} />
          <h2>{ending.title}</h2>
          {#if ending.body}<p>{ending.body}</p>{/if}
          {#if status === "failed"}{@render support()}{/if}
        </div>
      {/if}
    </div>
    {#if payload === undefined}
      <div class="k-error ap-warn">
        <Icon name="warn" />
        <h2>{m.hiddenTitle()}</h2>
        {#if status === "open"}<p>{m.hiddenBody()}</p>{/if}
      </div>
    {:else}
      <section class="k-part">
        <h2 id="ap-change">{m.changeTitle()}</h2>
        {#if status === "open"}<p class="muted">{m.changeNote()}</p>{/if}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <pre class="ap-payload" tabindex="0" role="region" aria-labelledby="ap-change">{payload}</pre>
      </section>
    {/if}
    <section class="k-part">
      <h2>{m.whoTitle()}</h2>
      <dl class="rd-set">
        <div>
          <dt>{m.agent()}</dt>
          <dd>{whoText(p.proposer)}</dd>
        </div>
        {#if p.summary.trim()}<div>
            <dt>{m.ownWords()}</dt>
            <dd>{plainText(p.summary)}</dd>
          </div>{/if}
        <div>
          <dt>{m.asked()}</dt>
          <dd><time datetime={p.created_at}>{at(p.created_at)}</time></dd>
        </div>
        {#if status === "open"}<div>
            <dt>{m.answerBefore()}</dt>
            <dd><time datetime={p.expires_at}>{at(p.expires_at)}</time></dd>
          </div>{/if}
      </dl>
      {#if status !== "failed"}{@render support()}{/if}
    </section>
  {/if}
</div>

<Confirm
  bind:open={() => here(asking), (open) => !open && (asking = undefined)}
  title={m.approveTitle()}
  action={m.accept()}
  busy={decide.isPending || status !== "open" || payload === undefined}
  onconfirm={() => send(true)}
>
  {#if p}<p>{m.approveBody({ agent: whoText(p.proposer) })}</p>{/if}
</Confirm>
