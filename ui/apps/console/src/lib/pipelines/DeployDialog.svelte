<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Deploy": what the checked version changes, one row per changed dataset, with a choice where data is at stake.
     No choice is made for the person, and Deploy waits until each has one. Closing does not stop a deploy. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/pipelines-edit.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import { changedDatasets, deployBody, problemsOf, undecided } from "./model.ts";
  import type { Decision, Pipeline, PipelinePlan } from "./model.ts";
  import { deployPipeline, deployStateQuery, pipelinesKey, resumeDeploy } from "./queries.ts";
  import { changeText, kindText, stateText } from "./text.ts";

  let {
    ws,
    pipeline,
    plan,
    owner,
    checking,
    open = $bindable(),
    onrecheck,
  }: {
    ws: string;
    pipeline: Pipeline;
    plan: PipelinePlan;
    /** Whom the pipeline runs as, in words. */
    owner: string;
    checking: boolean;
    open: boolean;
    /** Checks the pipeline again; the new plan comes in through `plan`. */
    onrecheck: () => void;
  } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let dialog: HTMLDialogElement | undefined = $state();
  let decisions = $state<Record<string, Decision>>({});
  let reason = $state("");
  let overDiverged = $state(false);

  const changed = $derived(changedDatasets(plan));
  const unchanged = $derived(plan.datasets.length - changed.length);
  const missing = $derived(undecided(plan, decisions));

  const reload = () => client.invalidateQueries({ queryKey: pipelinesKey(ws) });
  const send = createMutation(() => ({
    mutationFn: (how: "deploy" | "resume") =>
      how === "resume"
        ? resumeDeploy(ws, pipeline.id)
        : deployPipeline(ws, pipeline.id, {
            ...deployBody(plan, decisions, overDiverged),
            ...(reason.trim() ? { reason: reason.trim() } : {}),
          }),
    onSettled: reload,
  }));
  const poll = createQuery(() => ({
    ...deployStateQuery(ws, pipeline.id, send.data?.number ?? 0),
    enabled: send.data?.state === "pending",
    refetchInterval: (q: { state: { data?: { state: string } | null } }) =>
      (q.state.data?.state ?? "pending") === "pending" ? 2_000 : false,
  }));
  const result = $derived(send.data?.state === "pending" ? (poll.data ?? send.data) : send.data);
  const pending = $derived(send.isPending || result?.state === "pending");

  const refusal = $derived(send.error instanceof ApiError ? send.error.errorClass : undefined);
  const refused = $derived(send.error instanceof ApiError ? problemsOf(send.error.body?.details) : []);
  const stale = $derived(refusal === "KRISHIV_PIPELINE_STATE_DECISION_REQUIRED");
  const diverged = $derived(refusal === "KRISHIV_PIPELINE_VERSION_DIVERGED");
  const interrupted = $derived(refusal === "KRISHIV_PIPELINE_DEPLOY_INTERRUPTED");
  const ready = $derived(
    missing === 0 &&
      !pending &&
      !checking &&
      !stale &&
      !interrupted &&
      refused.length === 0 &&
      (!diverged || overDiverged),
  );

  // Choices are for one plan: another one starts without any.
  let seen = "";
  $effect(() => {
    if (plan.fingerprint === seen) return;
    seen = plan.fingerprint;
    decisions = {};
    overDiverged = false;
    untrack(() => send.reset());
  });

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    else if (!open && dialog.open) dialog.close();
  });

  function recheck(): void {
    send.reset();
    onrecheck();
  }

  const choiceText = (d: Decision) =>
    d === "keep" ? m.deployKeep() : d === "full_refresh" ? m.deployRebuild() : String(d);
</script>

<dialog
  bind:this={dialog}
  class="k-dialog pd"
  aria-labelledby="{uid}-h"
  oncancel={() => (open = false)}
  onclose={() => {
    if (!dialog?.open) open = false;
  }}
>
  <header><h2 id="{uid}-h">{m.deployTitle({ name: pipeline.name })}</h2></header>
  <div class="body stack">
    <p>{m.deployLead({ number: String(plan.version), owner })}</p>
    {#if !result}
      {#if changed.length === 0}
        <p>{m.deployNothing()}</p>
      {:else}
        <h3 id="{uid}-changed">{m.deployChanged()}</h3>
        <ul class="rows" aria-labelledby="{uid}-changed">
          {#each changed as d, i (d.name)}
            <li>
              <div class="what">
                <code>{d.name}</code>
                <div class="kind">
                  <span class="k-badge">{changeText(d.change)}</span>
                  <span class="muted">{kindText(d.kind)}</span>
                </div>
                {#each [...d.reasons, ...d.warnings] as line, at (at)}<p>{line}</p>{/each}
                {#if d.user_code}<p>{m.deployUserCode()}</p>{/if}
              </div>
              {#if d.decisions.length > 0}
                <div class="choice" role="radiogroup" aria-label={m.deployChoice({ name: d.name })}>
                  {#each d.decisions as choice (choice)}
                    <label>
                      <input
                        type="radio"
                        name="{uid}-{i}"
                        value={choice}
                        disabled={pending}
                        checked={decisions[d.name] === choice}
                        onchange={() => (decisions = { ...decisions, [d.name]: choice })}
                      />
                      <span>
                        {choiceText(choice)}
                        {#if choice === "keep"}
                          <small>{m.deployKeepHelp()}</small>
                        {:else if choice === "full_refresh"}
                          <small class:loses={d.full_refresh_may_lose_data}>
                            {d.full_refresh_may_lose_data ? m.deployRebuildLoses() : m.deployRebuildHelp()}
                          </small>
                        {/if}
                      </span>
                    </label>
                  {/each}
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if unchanged > 0}<p class="muted">{m.deployUnchanged({ count: unchanged })}</p>{/if}
      <Field label={m.deployReason()} id="{uid}-reason" hint={m.deployReasonHint()}>
        {#snippet control(at)}
          <input {...at} class="k-input" autocomplete="off" maxlength="1024" disabled={pending} bind:value={reason} />
        {/snippet}
      </Field>
    {/if}

    {#if stale}
      <p class="notice" role="alert">{m.deployStale()}</p>
    {:else if diverged}
      <div class="notice" role="alert">
        <p>{m.deployDiverged()}</p>
        <label class="over"><input type="checkbox" bind:checked={overDiverged} /> {m.deployDivergedAccept()}</label>
      </div>
    {:else if interrupted}
      <p class="notice" role="alert">{m.deployInterrupted()}</p>
    {:else if refused.length > 0}
      <ul class="notice" role="alert">
        {#each refused as p, i (i)}
          <li>
            {#if p.file && p.line}<strong>{m.problemPlace({ file: p.file, line: String(p.line) })}</strong><br />{/if}
            {p.message}
          </li>
        {/each}
      </ul>
    {:else if send.isError}
      <ErrorState error={send.error} />
    {/if}

    <p role="status">
      {#if checking}{m.checking()}
      {:else if pending}{m.deployPending()}
      {:else if result}{result.state === "live"
          ? m.deployLive({ number: String(result.number) })
          : m.deployEnded({ state: stateText(result.state) })}
      {:else if missing > 0}{m.deployMissing({ count: missing })}{/if}
    </p>
  </div>
  <footer>
    <button type="button" class="k-btn" onclick={() => (open = false)}>
      {pending || result ? m.close() : m.cancel()}
    </button>
    {#if stale}
      <button type="button" class="k-btn k-btn--primary" disabled={checking} onclick={recheck}>
        {m.deployCheckAgain()}
      </button>
    {:else if interrupted}
      <button type="button" class="k-btn k-btn--primary" disabled={pending} onclick={() => send.mutate("resume")}>
        {m.deployResume()}
      </button>
    {:else if !result}
      <button type="button" class="k-btn k-btn--primary" disabled={!ready} onclick={() => send.mutate("deploy")}>
        {pending ? m.deploying() : m.deploy()}
      </button>
    {/if}
  </footer>
</dialog>

<style>
  .pd {
    width: min(960px, 100%);
  }
  h3 {
    font: var(--t-section);
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .rows > li {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--space-3) var(--space-6);
    padding: var(--space-3) 0;
    border-top: 1px solid var(--border);
  }
  code,
  p {
    overflow-wrap: anywhere;
  }
  .kind {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1) var(--space-2);
    align-items: center;
    margin-top: var(--space-1);
  }
  .what p {
    margin-top: var(--space-1);
  }
  .muted,
  small {
    color: var(--muted);
  }
  .choice {
    display: grid;
    gap: var(--space-2);
    align-content: start;
  }
  .choice label {
    display: flex;
    gap: var(--space-2);
    align-items: baseline;
  }
  small {
    display: block;
  }
  small.loses {
    color: var(--err);
  }
  .notice {
    margin: 0;
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    list-style: none;
  }
  .over {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    margin-top: var(--space-2);
  }
  @media (max-width: 767px) {
    .rows > li {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
