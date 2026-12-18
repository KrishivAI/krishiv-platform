<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A schedule's next five runs ("a cron field that shows the next five run times in the chosen
     time zone"), from the server's own evaluator (`GET …/jobs/fires/preview`: no client evaluates cron),
     asked once typing pauses. Each run reads in the schedule's zone, with the UTC time beside it when the zone is
     not UTC; a time that did not exist that day says when it runs instead. The server's problem with the schedule
     shows here as it is typed; a server without the route says the runs show once saved. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { firePreviewQuery } from "#lib/jobs/queries.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";

  let { ws, expression, zone }: { ws: string; expression: string; zone: string } = $props();

  // What was last typed, once it stood still for a moment.
  let asked = $state({ expression: "", zone: "" });
  $effect(() => {
    const next = { expression: expression.trim(), zone };
    const timer = setTimeout(() => (asked = next), 400);
    return () => clearTimeout(timer);
  });
  const fires = createQuery(() => firePreviewQuery(ws, asked.expression, asked.zone));
  const problem = $derived.by(() => {
    const e = fires.error;
    if (!(e instanceof ApiError) || e.status !== 400) return undefined;
    const details = e.body?.details;
    const first = Array.isArray(details) ? (details[0] as { problem?: unknown } | undefined) : undefined;
    return typeof first?.problem === "string" ? first.problem : e.message;
  });

  /** An instant in a zone; a zone this browser does not know (the server's database may be newer) reads in UTC. */
  function when(at: string, timeZone: string): string {
    const options = { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" } as const;
    try {
      return new Intl.DateTimeFormat(locale(), { ...options, timeZone }).format(new Date(at));
    } catch {
      return new Intl.DateTimeFormat(locale(), { ...options, timeZone: "UTC" }).format(new Date(at));
    }
  }
</script>

<div class="jb-preview" aria-live="polite">
  <p class="k-label">{em.previewTitle()}</p>
  {#if asked.expression === ""}
    <p class="help">{em.previewNone()}</p>
  {:else if fires.isPending}
    <p class="help">{em.previewLoading()}</p>
  {:else if problem}
    <p class="k-field-msg">{problem}</p>
  {:else if fires.isError}
    <p class="help">{em.previewLater()}</p>
  {:else if fires.data.items.length === 0}
    <p class="help">{em.previewNever()}</p>
  {:else}
    <ol class="jb-fires">
      {#each fires.data.items as f (f.fire_time)}
        <li>
          <span>{when(f.fire_time, asked.zone)}</span>
          {#if asked.zone !== "UTC"}<span class="muted">{em.previewUtc({ time: when(f.fire_time, "UTC") })}</span>{/if}
          {#if f.dst === "gap_moved" && f.asked_local_time}
            <span class="muted">{em.previewGap({ time: f.asked_local_time.slice(11, 16) })}</span>
          {/if}
        </li>
      {/each}
    </ol>
  {/if}
</div>
