<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Your change", in place of the files: what the checked version does to each table, a choice where rows are at stake,
     and beside it the changed lines. No choice is made for the person, and "Put live" waits until each has one. Going
     back to the files does not stop a deploy: this stays, unseen, and knows how it ended. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import "#lib/jobs/compare.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { resolve } from "$app/paths";
  import { ApiError } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import * as jobText from "#lib/i18n/gen/jobs.ts";
  import * as c from "#lib/i18n/gen/pipelines-change.ts";
  import * as m from "#lib/i18n/gen/pipelines-edit.ts";
  import * as p from "#lib/i18n/gen/pipelines.ts";
  import { lineDiff } from "#lib/jobs/diff.ts";
  import JobList from "#lib/jobs/JobList.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { memberNamed, membersOf } from "./graph.ts";
  import { changedDatasets, datasetsOf, deployBody, fileChanges, problemsOf, undecided } from "./model.ts";
  import type { Decision, Pipeline, PipelinePlan, PlannedDataset } from "./model.ts";
  import {
    deployPipeline,
    deployedAsQuery,
    deployStateQuery,
    pipelinesKey,
    resumeDeploy,
    versionQuery,
  } from "./queries.ts";
  import { changeText, kindText, stateText } from "./text.ts";

  let {
    ws,
    pipeline,
    plan,
    owner,
    checking,
    shown,
    onback,
    onrecheck,
    onended,
  }: {
    ws: string;
    pipeline: Pipeline;
    plan: PipelinePlan;
    /** Whom the pipeline runs as, in words. */
    owner: string;
    checking: boolean;
    shown: boolean;
    /** Back to the files. */
    onback: () => void;
    /** Checks the pipeline again; the new plan comes in through `plan`. */
    onrecheck: () => void;
    /** After each answer to a deploy: it may have made a new version of the same files. */
    onended: () => void;
  } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let decisions = $state<Record<string, Decision>>({});
  let reason = $state("");
  let overDiverged = $state(false);

  /** How many tables that stay as they are have a row. */
  const STAY = 5;
  const changed = $derived(changedDatasets(plan));
  const same = $derived(plan.datasets.filter((d) => d.change === "unchanged"));
  const atStake = $derived(changed.filter((d) => d.decisions.length > 0));
  const missing = $derived(undecided(plan, decisions));
  const members = $derived(membersOf(plan));
  const titleOf = (name: string) => memberNamed(members, name)?.title ?? name;

  const reload = () => client.invalidateQueries({ queryKey: pipelinesKey(ws) });
  // A deploy whose answer was lost may still run: the next try of the same one must not start a second.
  const key = retryKey();
  const send = createMutation(() => ({
    mutationFn: (how: "deploy" | "resume") => {
      if (how === "resume") return resumeDeploy(ws, pipeline.id, key.headers({ how, pipeline: pipeline.id }));
      const body = {
        ...deployBody(plan, decisions, overDiverged),
        ...(reason.trim() ? { reason: reason.trim() } : {}),
      };
      return deployPipeline(ws, pipeline.id, body, key.headers({ how, pipeline: pipeline.id, body }));
    },
    onSuccess: () => key.done(),
    onSettled: () => {
      onended();
      return reload();
    },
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
  const stale = $derived(refusal === "KRISHIV_PLAN_STALE" || refusal === "KRISHIV_PIPELINE_STATE_DECISION_REQUIRED");
  const nothingOpen = $derived(refusal === "KRISHIV_PIPELINE_NO_OPEN_DEPLOY");
  const running = $derived(refusal === "KRISHIV_PIPELINE_DEPLOY_RUNNING");
  const taken = $derived(
    refusal === "KRISHIV_PIPELINE_TARGET_EXISTS" && send.error instanceof ApiError
      ? datasetsOf(send.error.body?.details)
      : [],
  );
  // The same deploy would be refused again: the files, a table or the person's rights must change first.
  const final = $derived(
    (send.error instanceof ApiError && send.error.status === 403) ||
      [
        "KRISHIV_PIPELINE_TARGET_EXISTS",
        "KRISHIV_PIPELINE_CHECK_ACTION_UNSUPPORTED",
        "KRISHIV_PIPELINE_FLOW_UNSUPPORTED",
        "KRISHIV_PIPELINE_DEPLOY_UNAVAILABLE",
      ].includes(refusal ?? "") ||
      refused.length > 0,
  );
  const diverged = $derived(refusal === "KRISHIV_PIPELINE_VERSION_DIVERGED");
  const interrupted = $derived(refusal === "KRISHIV_PIPELINE_DEPLOY_INTERRUPTED");
  const ready = $derived(
    missing === 0 &&
      !pending &&
      !checking &&
      !stale &&
      !nothingOpen &&
      !interrupted &&
      !final &&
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

  // Opened again after an answer, it starts over; a deploy in progress is shown until it ends.
  $effect(() => {
    if (!shown) return;
    untrack(() => {
      if (pending) return;
      if (send.data) {
        decisions = {};
        reason = "";
      }
      overDiverged = false;
      send.reset();
    });
  });

  function recheck(): void {
    send.reset();
    onrecheck();
  }

  /** What happens to one table, a line each. The server's reasons say more than "Definition changed". */
  const linesOf = (d: PlannedDataset): string[] => [
    ...(d.change === "definition_changed" && d.reasons.length > 0 ? [] : [changeText(d.change)]),
    ...d.reasons,
    ...d.warnings,
    ...(d.user_code ? [m.deployUserCode()] : []),
  ];

  // ---- Beside it: the changed lines, and who reads the changed tables ------------------------------------------------

  const after = createQuery(() => versionQuery(ws, pipeline.id, plan.version));
  const was = createQuery(() => ({
    ...deployedAsQuery(ws, pipeline.id, plan.compared_with ?? 0),
    enabled: plan.compared_with != null,
  }));
  const before = createQuery(() => ({
    ...versionQuery(ws, pipeline.id, was.data ?? 0),
    enabled: was.data != null,
  }));
  const readFailed = $derived([after, was, before].find((q) => q.isError));
  const files = $derived(
    after.data?.files && (plan.compared_with == null || before.data?.files)
      ? fileChanges(before.data?.files ?? [], after.data.files)
      : undefined,
  );
  /** Changed tables that were there before, each with the tables of this pipeline that read it. */
  const read = $derived(changed.filter((d) => d.change !== "added").flatMap((d) => memberNamed(members, d.name) ?? []));
  const word = (kind: string) => (kind === "add" ? p.diffAdded() : kind === "del" ? p.diffRemoved() : "");
  const linesIn = (text: string) => (text === "" ? [] : text.split("\n"));

  showSection("left", () => (shown ? { label: jobText.title(), body: jobs } : undefined));
  showSection("right", () =>
    shown
      ? { label: files?.length === 1 ? (files[0]?.path ?? c.files()) : c.files(), body: beside, phone: true }
      : undefined,
  );
  const page = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: pipeline.id }));
</script>

{#snippet jobs()}<JobList {ws} current={pipeline.id} pipelines />{/snippet}

{#snippet beside()}
  {#if readFailed}
    <ErrorState read error={readFailed.error} onRetry={() => void readFailed.refetch()} />
  {:else if was.data === null}
    <p>{c.filesUnknown()}</p>
  {:else if !files}
    <Loading lines={4} />
  {:else}
    {#each files as f (f.path)}
      <section class="pc-file">
        {#if files.length > 1}<h3>{f.path}</h3>{/if}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <pre
          class="k-diff"
          tabindex="0"
          role="region"
          aria-label={p.diffLabel({
            path: f.path,
          })}>{#each lineDiff(linesIn(f.before), linesIn(f.after)) as l, i (i)}<span class={l.kind}
              >{#if word(l.kind)}<span class="sr-only">{word(l.kind)}: </span>{/if}{l.text}
</span>{/each}</pre>
      </section>
    {:else}
      <p>{c.filesSame()}</p>
    {/each}
  {/if}
  {#each read as t (t.name)}
    <section class="jb-part" aria-labelledby="{uid}-reads-{t.name}">
      <h2 id="{uid}-reads-{t.name}">{read.length === 1 ? c.readers() : c.readersOf({ name: t.title })}</h2>
      {#if t.readBy.length > 0}
        <ul class="k-list">
          {#each t.readBy as name (name)}
            {@const kind = memberNamed(members, name)?.dataset?.kind}
            <ListRow icon="table" name={titleOf(name)} line={kind ? kindText(kind) : undefined} />
          {/each}
        </ul>
      {:else}
        <p>{c.readersNone()}</p>
      {/if}
    </section>
  {/each}
  {#if read.length > 0}<p class="pc-note">{c.readersNote()}</p>{/if}
{/snippet}

{#snippet actions()}
  <button type="button" class="k-btn" onclick={onback}>{c.back()}</button>
  {#if stale || nothingOpen}
    <button type="button" class="k-btn k-btn--primary" disabled={checking} onclick={recheck}>
      {m.deployCheckAgain()}
    </button>
  {:else if interrupted}
    <button type="button" class="k-btn k-btn--primary" disabled={pending} onclick={() => send.mutate("resume")}>
      {m.deployResume()}
    </button>
  {:else if result && !pending}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above -->
    <a class="k-btn k-btn--primary" href={page}>{c.open()}</a>
  {:else if !final}
    <button type="button" class="k-btn k-btn--primary" disabled={!ready} onclick={() => send.mutate("deploy")}>
      {pending ? m.deploying() : running ? m.deployAgain() : c.putLive()}
    </button>
  {/if}
{/snippet}

<div class="k-page" hidden={!shown}>
  <PageHead
    title={c.title()}
    lead={result?.state === "live"
      ? c.leadLive({ name: pipeline.name, owner })
      : c.lead({ name: pipeline.name, number: String(plan.version), owner })}
    {actions}
    bar
  />

  {#if stale}
    <p class="notice" role="alert">{m.deployStale()}</p>
  {:else if nothingOpen}
    <p class="notice" role="alert">{m.deployNoOpen()}</p>
  {:else if running}
    <p class="notice" role="alert">{m.deployRunning()}</p>
  {:else if diverged}
    <div class="notice" role="alert">
      <p>{m.deployDiverged()}</p>
      <label class="over"><input type="checkbox" bind:checked={overDiverged} /> {m.deployDivergedAccept()}</label>
    </div>
  {:else if interrupted}
    <p class="notice" role="alert">{m.deployInterrupted()}</p>
  {:else if refused.length > 0}
    <ul class="notice" role="alert">
      {#each refused as x, i (i)}
        <li>
          {#if x.file && x.line}<strong>{m.problemPlace({ file: x.file, line: String(x.line) })}</strong><br />{/if}
          {x.message}
        </li>
      {/each}
    </ul>
  {:else if send.isError}
    <ErrorState error={send.error} />
    {#if taken.length > 0}
      <ul aria-label={m.deployTaken()}>
        {#each taken as name (name)}<li><code>{name}</code></li>{/each}
      </ul>
    {/if}
  {/if}

  <p class="said" role="status">
    {#if checking}{m.checking()}
    {:else if pending}{m.deployPending()}
    {:else if result}{result.state === "live"
        ? m.deployLive({ number: String(result.number) })
        : m.deployEnded({ state: stateText(result.state) })}
    {:else if missing > 0}{m.deployMissing({ count: missing })}{/if}
  </p>

  <section class="jb-part" aria-labelledby="{uid}-tables">
    <h2 id="{uid}-tables">{c.tables()}</h2>
    {#if changed.length === 0}<p>{m.deployNothing()}</p>{/if}
    <ul class="k-list" aria-labelledby="{uid}-tables">
      {#each changed as d (d.name)}
        <li class="k-item">
          <span class="ic"><Icon name="table" /></span>
          <div class="txt">
            <span class="name" title={d.name}>{titleOf(d.name)}</span>
            {#each linesOf(d) as line, at (at)}<span class="line">{line}</span>{/each}
          </div>
        </li>
      {/each}
      {#each same.slice(0, STAY) as d (d.name)}
        <ListRow icon="table" name={titleOf(d.name)} line={c.stays()} />
      {/each}
    </ul>
    {#if same.length > STAY}<p class="pc-note">{c.staysMore({ count: same.length - STAY })}</p>{/if}
  </section>

  {#if !result}
    {#if atStake.length > 0}
      <section class="jb-part" aria-labelledby="{uid}-rows">
        <h2 id="{uid}-rows">{c.rows()}</h2>
        {#each atStake as d, i (d.name)}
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
                  {#if choice === "keep"}
                    <strong>{c.keep({ name: titleOf(d.name) })}</strong>
                    <small>{m.deployKeepHelp()}</small>
                  {:else if choice === "full_refresh"}
                    <strong>{c.rebuild({ name: titleOf(d.name) })}</strong>
                    <small class:loses={d.full_refresh_may_lose_data}>
                      {d.full_refresh_may_lose_data ? m.deployRebuildLoses() : m.deployRebuildHelp()}
                    </small>
                  {:else}<strong>{choice}</strong>{/if}
                </span>
              </label>
            {/each}
          </div>
        {/each}
      </section>
    {/if}
    <div class="jb-part k-measure">
      <Field label={m.deployReason()} id="{uid}-reason" hint={m.deployReasonHint()}>
        {#snippet control(at)}
          <input {...at} class="k-input" autocomplete="off" maxlength="1024" disabled={pending} bind:value={reason} />
        {/snippet}
      </Field>
    </div>
  {/if}
</div>

<style>
  [hidden] {
    display: none;
  }
  .said:empty {
    display: none;
  }
  .notice {
    margin: 0 0 var(--space-3);
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    list-style: none;
    overflow-wrap: anywhere;
  }
  .over {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    margin-top: var(--space-2);
  }
  .choice {
    border-top: 1px solid var(--border);
  }
  .choice + .choice {
    margin-top: var(--space-6);
  }
  .choice label {
    display: flex;
    gap: var(--space-3);
    align-items: baseline;
    padding: var(--space-3) 0;
    border-bottom: 1px solid var(--border);
    cursor: pointer;
  }
  .choice strong {
    font-weight: 500;
    overflow-wrap: anywhere;
  }
  small {
    display: block;
    color: var(--text-2);
    font-size: inherit;
  }
  small.loses {
    color: var(--err);
  }
  .pc-file + .pc-file {
    margin-top: var(--space-4);
  }
  .pc-file h3 {
    margin-bottom: var(--space-2);
    font: 600 14px/20px var(--font-text);
    overflow-wrap: anywhere;
  }
  .pc-note {
    margin-top: var(--space-3);
    color: var(--text-2);
  }
  /* The section is narrow: a long line goes on in the next row, set in from where it starts. */
  .pc-file .k-diff span:not(.sr-only) {
    padding-left: calc(10px + 4ch);
    text-indent: -4ch;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .k-diff .sr-only {
    display: inline;
    padding: 0;
  }
</style>
