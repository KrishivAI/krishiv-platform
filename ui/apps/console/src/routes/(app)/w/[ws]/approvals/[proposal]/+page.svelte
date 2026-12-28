<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One proposal: the operation and its exact arguments before the agent's own words, and the decision. Approving runs
     the change as the person who approves, so it is offered only while the whole payload is on the page. -->
<script lang="ts">
  import "#lib/alerts/alerts.css";
  import "#lib/approvals/approvals.css";
  import "#lib/queries/queries.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Decide from "#lib/approvals/Decide.svelte";
  import { payloadText, plainText, stateAt, stateView, whoText } from "#lib/approvals/model.ts";
  import { PROPOSAL_EVENTS, proposalQuery } from "#lib/approvals/queries.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/approvals.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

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

  const p = $derived(proposal.data);
  const missing = $derived(proposal.error instanceof ApiError && proposal.error.status === 404);
  const status = $derived(p ? stateAt(p, now) : "");
  const view = $derived(stateView(status));
  const payload = $derived(p ? payloadText(p.payload) : undefined);
  const agent = $derived(p ? whoText(p.proposer) : "");
  const decidedBy = $derived(p?.decided_by ? (p.decided_by.id === me.data?.id ? m.you() : whoText(p.decided_by)) : "");
  const at = (iso: string): string => startedText(iso, now, locale());

  let decide = $state<Decide>();
  let busy = $state(false);
</script>

<svelte:head><title>{p?.target ?? m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/approvals", { ws })}>{m.title()}</a>
  </nav>
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search" />
  {:else if proposal.isError && !p}
    <ErrorState read error={proposal.error} onRetry={() => proposal.refetch()} />
  {:else if !p}
    <Loading lines={6} />
  {:else}
    <div class="k-page-head">
      <div class="row">
        <h1 class="ap-id">{p.target}</h1>
        <span class={badgeClass(view.tone)}>{view.word}</span>
      </div>
      {#if status === "open"}
        <div class="actions">
          <button class="k-btn" type="button" disabled={busy} onclick={() => decide?.ask("reject", p)}>
            {m.reject()}
          </button>
          {#if payload !== undefined}
            <button class="k-btn k-btn--primary" type="button" disabled={busy} onclick={() => decide?.ask("accept", p)}>
              {m.accept()}
            </button>
          {/if}
        </div>
      {/if}
    </div>

    <div class="al-stack">
      <Decide bind:this={decide} bind:busy {ws} {now} only={id} />

      <section class="k-panel" aria-labelledby="ap-payload">
        <div class="k-panel-head"><h2 id="ap-payload">{m.payloadTitle()}</h2></div>
        <div class="k-panel-body al-text">
          {#if payload === undefined}
            <p>{status === "open" ? m.payloadHidden() : m.payloadHiddenDecided()}</p>
          {:else}
            <p>{m.payloadIntro()}</p>
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <pre
              class="k-code ap-payload"
              tabindex="0"
              role="region"
              aria-label={m.payloadLabel({ target: p.target })}>{payload}</pre>
          {/if}
        </div>
      </section>

      <section class="k-panel" aria-labelledby="ap-facts">
        <div class="k-panel-head"><h2 id="ap-facts">{m.factsTitle()}</h2></div>
        <div class="k-panel-body">
          <dl class="qy-dl">
            <dt>{m.factOperation()}</dt>
            <dd class="mono">{p.target}</dd>
            <dt>{m.factObject()}</dt>
            <dd>{p.object_type} <span class="mono">{p.object_id}</span></dd>
            <dt>{m.factNeeds()}</dt>
            <dd>{m.needs({ verb: p.verb, type: p.object_type })}</dd>
            <dt>{m.factAgent()}</dt>
            <dd>{agent}</dd>
            <dt>{m.factSummary()}</dt>
            <dd>{plainText(p.summary)}</dd>
            <dt>{m.factFiled()}</dt>
            <dd><time datetime={p.created_at}>{at(p.created_at)}</time></dd>
            <dt>{m.factExpires()}</dt>
            <dd><time datetime={p.expires_at}>{at(p.expires_at)}</time></dd>
            {#if decidedBy}
              <dt>{m.factDecidedBy()}</dt>
              <dd>{decidedBy}</dd>
            {/if}
            {#if p.error_class}
              <dt>{m.factError()}</dt>
              <dd class="mono">{p.error_class}</dd>
            {/if}
          </dl>
        </div>
      </section>
    </div>
  {/if}
</div>
