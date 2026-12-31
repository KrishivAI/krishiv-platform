<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What broke a run, first on its page: the last error line of the first failed step, which step and after how long,
     what to do now, and the names support asks for. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import * as jobs from "#lib/i18n/gen/jobs.ts";
  import * as m from "#lib/i18n/gen/jobs-run.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { failureLineQuery } from "./log.ts";
  import type { Attempt } from "./model.ts";
  import { attemptTook } from "./run-view.ts";

  type Props = {
    ws: string;
    run: string;
    failure: Attempt;
    /** The page's buttons, where they stand here and not in its bar. */
    actions?: Snippet | undefined;
    /** Set to the failed statement, from 1, when the log names it. */
    statement?: number | undefined;
  };
  let { ws, run, failure, actions, statement = $bindable() }: Props = $props();

  // Without the line the class still says what happened, so a failed read shows nothing of its own.
  const line = createQuery(() =>
    failureLineQuery(
      failure.started_at
        ? { ws, run, task: failure.task_key, pass: failure.repair_pass, attempt: failure.attempt }
        : undefined,
    ),
  );
  $effect(() => {
    statement = line.data?.statement;
  });
  const query = $derived(line.data?.queryId ?? failure.query_ids.at(-1));
  const took = $derived(attemptTook(failure, locale()));
</script>

<section class="k-error" aria-labelledby="jb-failure-title">
  <Icon name="err" />
  <h2 id="jb-failure-title" class="jb-broke">{line.data?.text ?? m.stepFailed({ task: failure.task_key })}</h2>
  <p>
    {took === undefined ? m.inStep({ task: failure.task_key }) : m.inStepAfter({ task: failure.task_key, took })}
    {#if !line.data && !failure.error_class}{jobs.failureNoClass()}{/if}
  </p>
  {#if actions}<div class="acts jb-acts">{@render actions()}</div>{/if}
  <details class="jb-support">
    <summary>{m.supportTitle()}</summary>
    <dl>
      {#if failure.error_class}
        <dt>{m.supportClass()}</dt>
        <dd><code>{failure.error_class}</code></dd>
      {/if}
      <dt>{m.supportRun()}</dt>
      <dd><code>{run}</code></dd>
      <dt>{m.supportStep()}</dt>
      <dd>{failure.task_key}, {jobs.attemptTitle({ n: failure.attempt })}</dd>
      {#if query}
        <dt>{m.supportQuery()}</dt>
        <dd><a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: query })}>{m.failedQuery()}</a></dd>
      {/if}
    </dl>
  </details>
</section>
