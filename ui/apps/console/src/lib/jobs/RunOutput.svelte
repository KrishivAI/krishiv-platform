<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What one attempt of a SQL task kept of its last result: its size, and its first rows when asked. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/jobs-run.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { cellText, isNumeric } from "#lib/sql/cells.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import type { LogOf } from "./log.ts";
  import { taskOutputQuery } from "./queries.ts";

  let { of }: { of: LogOf } = $props();

  // The rows are read only when asked: each such read is in the audit log.
  let asked = $state(false);
  const about = createQuery(() => taskOutputQuery(of, false));
  const kept = createQuery(() => ({ ...taskOutputQuery(of, true), enabled: asked }));

  const title = $derived(m.outputTitle({ task: of.task }));
  const refused = $derived(kept.error instanceof ApiError && kept.error.status === 403);
  const columns = $derived(kept.data?.columns ?? []);
  const rows = $derived(kept.data?.rows ?? []);
  const numeric = $derived(columns.map((c) => isNumeric(c.type)));
</script>

<section class="jb-log">
  <header>
    <h3>{title}</h3>
    <span class="jb-quiet">
      {of.pass > 0 ? m.logAttemptPass({ n: of.attempt, pass: of.pass }) : m.logAttempt({ n: of.attempt })}
    </span>
    <span class="jb-log-tools">
      {#if about.data?.state === "captured" && about.data.row_count > 0 && !asked}
        <button class="k-btn k-btn--sm" type="button" onclick={() => (asked = true)}>{m.outputShow()}</button>
      {/if}
    </span>
  </header>
  {#if about.isError}
    <ErrorState read error={about.error} onRetry={() => about.refetch()} />
  {:else if !about.data}
    <Loading />
  {:else if about.data.state === "not_requested"}
    <p class="jb-quiet">{m.outputNotKept()}</p>
  {:else if about.data.state !== "captured"}
    <p class="jb-quiet">{m.outputUnavailable({ reason: about.data.reason ?? about.data.state })}</p>
  {:else if about.data.row_count === 0}
    <p class="jb-quiet">{m.outputNone()}</p>
  {:else}
    <p class="jb-quiet">
      {m.outputRows({ count: about.data.row_count })}, {dataBytes(
        about.data.bytes,
        locale(),
      )}{#if about.data.truncated}. {m.outputTruncated()}{/if}
    </p>
    {#if asked}
      {#if refused}
        <p role="alert">{m.outputRefused()}</p>
      {:else if kept.isError}
        <ErrorState read error={kept.error} onRetry={() => kept.refetch()} />
      {:else if !kept.data}
        <Loading />
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={title}>
          <table class="k-grid">
            <thead>
              <tr>
                {#each columns as column, i (i)}
                  <th scope="col" class={{ num: numeric[i] }}>{column.name}</th>
                {/each}
              </tr>
            </thead>
            <tbody>
              {#each rows as row, r (r)}
                <tr>
                  {#each numeric as num, i (i)}
                    {@const text = cellText(row[i])}
                    <td class={{ num }}>
                      {#if text === null}<span class="nul">NULL</span>{:else}{text}{/if}
                    </td>
                  {/each}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {/if}
  {/if}
</section>
