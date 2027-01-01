<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Set up with your agent", `/w/{ws}/onboarding` (AO1-P). The five steps with the
     state the server computes from its records (GET …/onboarding; nothing here marks a step), the MCP commands to
     copy, the sample-data button (AO1-5's route; the person's click, R5) and the connection form's
     entry (AO1-6: the only place a connection string is typed). Usable without an agent: each step says what to
     do in the console. One step is open at a time: the first one not done, or the one the person opened. Hide (`:dismiss`) stops Home's first-run redirect; `:restore` undoes it. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- the catalog's connection form and the SQL editor ship in other PRs: their paths go through consolePath (nav.ts), which applies the base as resolve() does */
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { tick, untrack } from "svelte";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/onboarding.ts";
  import * as sampleText from "#lib/i18n/gen/sample.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { consolePath } from "#lib/nav.ts";
  import {
    AGENT_PROMPT,
    agentCommands,
    currentStep,
    finished,
    knownSteps,
    mcpAddress,
    type Onboarding,
    onboardingKey,
    ONBOARDING_TOPIC,
    onboardingQuery,
    shellSafe,
    type StepName,
  } from "#lib/onboarding.ts";
  import { SAMPLE_QUERY, sampleRefused } from "#lib/sample.ts";
  import SampleData from "#lib/SampleData.svelte";
  import { capabilitiesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  const ob = createQuery(() => onboardingQuery(ws));
  const live = getLive();
  $effect(() => live?.watch([ONBOARDING_TOPIC]));

  // Only when nothing was ever read: a later 404 keeps the steps, with the error above them.
  const absent = $derived(!ob.data && ob.error instanceof ApiError && [404, 405].includes(ob.error.status));
  const address = $derived(mcpAddress(page.url.origin, ws));
  const commands = $derived(agentCommands(address));
  const current = $derived(ob.data ? currentStep(ob.data) : undefined);
  const steps = $derived(ob.data ? knownSteps(ob.data) : []);
  // Then "Go to Home" is the page's main button, not a step's.
  const allDone = $derived(ob.data ? finished(ob.data) : false);
  const doneCount = $derived(steps.filter((s) => s.done).length);
  // The connection form's entry shows only with the right to create a connection, as "+ New" does (menu.ts). Until
  // the capability report is in (or when it failed) neither the entry nor the who-can line shows; nor while the
  // release has no connections at all, since no admin could help then.
  const caps = createQuery(() => capabilitiesQuery(ws));
  // The sample's button waits for the first answer, so it does not come and go; a report that failed hides nothing.
  const asking = $derived(caps.isPending && caps.failureCount === 0);
  const canConnect = $derived(caps.data?.create.includes("connection") ?? false);
  const askToConnect = $derived(caps.data?.refused.includes("connection") ?? false);
  const base = $derived(consolePath(`/w/${encodeURIComponent(ws)}`));

  const reread = () => client.invalidateQueries({ queryKey: onboardingKey(ws) });

  const sample = createMutation(() => ({
    mutationFn: async () => {
      await api.POST("/api/v1/w/{ws}/samples:install", { params: { path: { ws } } });
    },
    onSettled: reread,
  }));

  const visibility = createMutation(() => ({
    mutationFn: async (verb: "dismiss" | "restore") => {
      const params = { params: { path: { ws } } };
      if (verb === "dismiss") await api.POST("/api/v1/w/{ws}/onboarding:dismiss", params);
      else await api.POST("/api/v1/w/{ws}/onboarding:restore", params);
      return verb;
    },
    onSuccess: async (verb: "dismiss" | "restore") => {
      // The cache says hidden even if the re-read fails, so Home does not send the person straight back.
      if (verb === "dismiss") {
        client.setQueryData<Onboarding>(onboardingKey(ws), (old) => (old ? { ...old, dismissed: true } : old));
      }
      await reread();
      if (verb === "dismiss") await goto(resolve("/(app)/w/[ws]", { ws }));
    },
  }));

  const sampleState = $derived(sample.isPending ? "installing" : (ob.data?.sample.state ?? "absent"));

  const TITLES: Record<StepName, () => string> = {
    installed: m.installedTitle,
    organization: m.organizationTitle,
    mcp_connected: m.mcpTitle,
    data_connected: m.dataTitle,
    first_query: m.queryTitle,
  };

  // These two were done before anyone could open the page: with nothing left to do, they do not open.
  const opens = (step: Onboarding["steps"][number]) =>
    !step.done || (step.step !== "installed" && step.step !== "organization");

  // The step the person opened (or closed: `null`) in this workspace; without one, the first step not done is open.
  let chosen = $state<{ ws: string; step: StepName | null } | undefined>();
  const open = $derived(chosen?.ws === ws ? chosen.step : (current ?? null));
  const uid = $props.id();
  const bodyId = (step: StepName) => `${uid}-${step}`;
  const headId = (step: StepName) => `${uid}-${step}-head`;

  // A step that gets done while the person is in it closes: the keyboard goes on at the step that opens instead.
  $effect.pre(() => {
    const next = open;
    untrack(() => {
      const left = document.activeElement?.closest(".ob-body");
      if (!left || next === null || left.id === bodyId(next)) return;
      void tick().then(() => document.getElementById(headId(next))?.focus());
    });
  });

  const when = (at: string | null | undefined) =>
    at ? new Intl.DateTimeFormat(locale(), { dateStyle: "medium", timeStyle: "short" }).format(new Date(at)) : "";

  let copied = $state<string | undefined>();
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      return; // no clipboard: the text stays selectable on the page
    }
    copied = text;
    clearTimeout(copyTimer);
    copyTimer = setTimeout(() => (copied = undefined), 2000);
  }
  $effect(() => () => clearTimeout(copyTimer));
</script>

{#snippet copyable(text: string, label: string, primary = false)}
  <div class="ob-copy">
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="k-code" tabindex="0" role="region" aria-label={label}>{text}</pre>
    <button
      class="k-btn k-btn--sm"
      class:k-btn--primary={primary}
      onclick={() => copy(text)}
      aria-label={`${st.copy()}: ${label}`}
    >
      <Icon name={copied === text ? "check" : "copy"} small />{copied === text ? st.copied() : st.copy()}
    </button>
  </div>
{/snippet}

{#snippet notes()}
  <p>{m.installedBody()}</p>
  <p>{m.agentOther()}</p>
  <p>{sampleText.sampleNote()}</p>
  <p>{m.dismissNote()}</p>
{/snippet}

{#snippet more()}
  <MoreMenu name={m.title()}>
    {#snippet items(close)}
      <button
        role="menuitem"
        onclick={() => {
          close();
          if (!visibility.isPending) visibility.mutate("dismiss");
        }}
      >
        {m.dismiss()}
      </button>
    {/snippet}
  </MoreMenu>
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={m.title()}
    help={ob.data ? notes : undefined}
    actions={ob.data && !ob.data.dismissed ? more : undefined}
  />
  <span class="sr-only" aria-live="polite">{copied ? st.copied() : ""}</span>

  {#if ob.isPending}
    <Loading />
  {:else if absent}
    <p>{m.notAvailable()}</p>
    <SampleData {ws} editor={`${base}/sql`} />
    <a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{m.goHome()}</a>
  {:else if ob.isError && !ob.data}
    <ErrorState read error={ob.error} onRetry={() => ob.refetch()} />
  {:else if ob.data}
    {@const s = ob.data}
    <!-- A failed re-read (on an interval) keeps the last steps and says so above them. -->
    {#if ob.isError}<ErrorState read error={ob.error} onRetry={() => ob.refetch()} />{/if}
    {#if visibility.isError}<ErrorState error={visibility.error} />{/if}
    <section class="stack ob-intro">
      <p>{m.intro()}</p>
      {@render copyable(AGENT_PROMPT, m.title())}
      <p class="muted">{m.noAgent()}</p>
      <div class="k-callout k-callout--plain">
        <Icon name="lock" />
        <p>{m.secretsRule()}</p>
      </div>
    </section>

    {#if allDone}
      <div class="k-callout k-callout--ok ob-done" role="status">
        <Icon name="check" />
        <p>{m.allDone()}</p>
      </div>
    {:else}
      <p class="muted ob-count" role="status">{m.progress({ done: String(doneCount), total: String(steps.length) })}</p>
    {/if}

    <ol class="ob-steps">
      {#each steps as step (step.step)}
        {@const shown = open === step.step && opens(step)}
        <li class:done={step.done} aria-current={step.step === current ? "step" : undefined}>
          <div class="ob-head">
            <h2>
              {#if opens(step)}
                <button
                  id={headId(step.step)}
                  type="button"
                  aria-expanded={shown}
                  aria-controls={shown ? bodyId(step.step) : undefined}
                  onclick={() => (chosen = { ws, step: shown ? null : step.step })}
                >
                  {TITLES[step.step]()}
                </button>
              {:else}{TITLES[step.step]()}{/if}
            </h2>
            {#if step.done}
              <span class="k-badge k-badge--ok">
                {step.at ? m.stepDone({ time: when(step.at) }) : m.stepDoneNoTime()}
              </span>
            {:else if step.step === "data_connected" && !shown && sampleState === "installing"}
              <span class="k-badge" role="status">{sampleText.sampleInstalling()}</span>
            {:else if step.step === "data_connected" && !shown && (sampleState === "failed" || sample.isError)}
              <!-- A closed step does not hide that its loading failed. -->
              <span class="k-badge k-badge--err" role="alert">{sampleText.sampleFailed()}</span>
            {:else}
              <span class="k-badge">{m.stepNotDone()}</span>
            {/if}
          </div>
          {#if shown}
            <div class="ob-body" id={bodyId(step.step)}>
              {#if step.step === "installed"}
                <p>{m.installedBody()}</p>
              {:else if step.step === "organization"}
                <p>{m.organizationBody()}</p>
              {:else if step.step === "mcp_connected"}
                <p>{m.mcpBody()}</p>
                <p class="muted">{m.mcpAddress()} <code>{address}</code></p>
                {#each commands as c, i (c.agent)}
                  {@const label =
                    c.agent === "claude" ? m.agentClaude() : c.agent === "codex" ? m.agentCodex() : m.agentCursor()}
                  <h3>{label}</h3>
                  {@render copyable(c.text, label, i === 0 && !allDone)}
                {/each}
                {#if !shellSafe(address)}<p class="help">{m.mcpNoCommand()}</p>{/if}
              {:else if step.step === "data_connected"}
                <p>{m.dataBody()}</p>
                <div class="stack">
                  {#if sampleState === "installed"}
                    <p role="status"><Icon name="check" small /> {sampleText.sampleInstalled()}</p>
                  {:else if sampleState === "installing"}
                    <p role="status" aria-busy="true">{sampleText.sampleInstalling()}</p>
                  {:else}
                    {#if sample.isError}
                      <!-- The API's answer (class, message, support id): a 403 or 429 is not fixed by a retry. -->
                      <ErrorState error={sample.error} title={sampleText.sampleFailed()} />
                    {:else if sampleState === "failed"}
                      <div class="k-callout k-callout--err" role="alert">
                        <Icon name="err" />
                        <p>{sampleText.sampleFailed()}</p>
                      </div>
                    {/if}
                    {#if asking}
                      <Loading lines={1} />
                    {:else if sampleRefused(caps.data)}
                      <p class="help">{sampleText.sampleNoRight()}</p>
                    {:else}
                      <div>
                        <button class="k-btn" class:k-btn--primary={!allDone} onclick={() => sample.mutate()}>
                          {sampleState === "failed" || sample.isError
                            ? sampleText.sampleRetry()
                            : sampleText.sampleLoad()}
                        </button>
                      </div>
                    {/if}
                  {/if}
                  {#if canConnect}
                    <div>
                      <a class="k-btn" href={`${base}/catalog/__connect`}>{m.ownData()}</a>
                    </div>
                    <p class="help">{m.ownDataNote()}</p>
                  {:else if askToConnect}
                    <p class="help">{m.ownDataNoRight()}</p>
                  {/if}
                </div>
              {:else if step.step === "first_query"}
                <p>{m.queryBody()}</p>
                {@render copyable(SAMPLE_QUERY, m.queryTitle())}
                <div>
                  <a class="k-btn" class:k-btn--primary={!allDone} href={`${base}/sql`}>{sampleText.queryEditor()}</a>
                </div>
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ol>

    <section class="stack ob-foot">
      {#if s.dismissed}
        <p>{m.dismissed()}</p>
        <div>
          <button class="k-btn" disabled={visibility.isPending} onclick={() => visibility.mutate("restore")}>
            {m.restore()}
          </button>
        </div>
      {:else}
        <div>
          <a class="k-btn" class:k-btn--primary={allDone} href={resolve("/(app)/w/[ws]", { ws })}>{m.goHome()}</a>
        </div>
      {/if}
    </section>
  {/if}
</div>

<style>
  /* The head's only action is the small menu: it stays beside the title at every width. */
  .k-page > :global(.k-page-head) {
    flex-wrap: nowrap;
    align-items: flex-start;
  }
  .k-page > :global(.k-page-head .actions) {
    flex: none;
    width: auto;
    margin-left: auto;
  }
  .ob-intro {
    max-width: var(--w-text);
  }
  .ob-done {
    margin-top: 16px;
    max-width: var(--w-form);
  }
  .ob-count {
    margin-top: 16px;
  }
  .ob-steps {
    list-style: none;
    margin: 24px 0;
    padding: 0;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 34rem), 1fr));
    align-items: start;
    gap: 16px;
    counter-reset: ob;
  }
  .ob-steps > li {
    counter-increment: ob;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    padding: 14px 20px 14px 56px;
    position: relative;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 8px;
  }
  .ob-steps code {
    overflow-wrap: anywhere;
  }
  /* A long label (a translation) wraps inside the button instead of widening the card. */
  .ob-copy .k-btn,
  .ob-steps .k-btn {
    white-space: normal;
    height: auto;
    min-height: var(--ctl-h);
    max-width: 100%;
    line-height: 1.3;
    padding-block: 6px;
    text-align: left;
  }
  .ob-steps > li::before {
    content: counter(ob);
    position: absolute;
    left: 16px;
    top: 14px;
    width: 26px;
    height: 26px;
    display: grid;
    place-items: center;
    border-radius: 50%;
    border: 1px solid var(--border-strong);
    font: 600 12px/1 var(--font-mono);
    color: var(--muted);
  }
  .ob-steps > li[aria-current="step"] {
    border-color: var(--gold);
  }
  .ob-steps > li[aria-current="step"]::before {
    border-color: var(--gold);
    color: var(--gold);
  }
  .ob-steps > li.done::before {
    content: "✓";
    color: var(--ok);
    border-color: var(--ok);
  }
  .ob-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }
  .ob-head h2 {
    margin: 0;
    font-size: 16px;
    line-height: 26px;
  }
  .ob-head button {
    all: unset;
    cursor: pointer;
    border-radius: var(--radius-sm);
  }
  .ob-head button:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: 2px;
  }
  /* The whole line opens the step, not only its words. */
  .ob-head button::after {
    content: "";
    position: absolute;
    inset: 0;
    border-radius: var(--radius-md);
  }
  /* A finger's height for the name itself; the margin keeps the line as it is. The state is under the name in every
     step, whatever the name's length. */
  @media (pointer: coarse), (max-width: 767px) {
    /* The help button stays beside the title, also where the title takes two lines. */
    .k-page > :global(.k-page-head) {
      gap: 0;
    }
    .k-page > :global(.k-page-head .k-title-row) {
      flex-wrap: nowrap;
    }
    .ob-head {
      flex-direction: column;
      align-items: flex-start;
    }
    .ob-head button {
      display: inline-flex;
      align-items: center;
      min-width: var(--ctl-h-touch);
      min-height: var(--ctl-h-touch);
      margin-block: -9px;
    }
  }
  /* Above the line's own press area. */
  .ob-body {
    position: relative;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 8px;
  }
  h3 {
    margin: 8px 0 0;
    font-size: 13px;
  }
  .ob-copy {
    display: flex;
    gap: 8px;
    align-items: flex-start;
  }
  .ob-copy pre {
    flex: 1;
    min-width: 0;
    white-space: pre-wrap;
    word-break: break-all;
  }
</style>
