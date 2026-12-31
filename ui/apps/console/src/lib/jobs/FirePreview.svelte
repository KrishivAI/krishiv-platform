<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A schedule's next run on one line, from the server's own evaluator (`GET …/jobs/fires/preview`: no client
     evaluates cron), asked once typing pauses. It reads in the schedule's zone, with the UTC time beside it when the
     zone is not UTC. When one of the next five runs asks for a time that does not exist that day, a second line says
     when it runs instead. The server's problem with the schedule shows here as it is typed; a server without the
     route says the runs show once saved. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { firePreviewQuery } from "#lib/jobs/preview-query.ts";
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
  const next = $derived(fires.data?.items[0]);
  const moved = $derived(fires.data?.items.find((f) => f.dst === "gap_moved" && f.asked_local_time));
  const problem = $derived.by(() => {
    const e = fires.error;
    if (!(e instanceof ApiError) || e.status !== 400) return undefined;
    const details = e.body?.details;
    const first = Array.isArray(details) ? (details[0] as { problem?: unknown } | undefined) : undefined;
    return typeof first?.problem === "string" ? first.problem : e.message;
  });

  /** An instant in a zone; a zone this browser does not know (the server's database may be newer) reads in UTC. */
  function when(at: string, timeZone: string): string {
    const options = {
      weekday: "short",
      day: "numeric",
      month: "short",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    } as const;
    try {
      return new Intl.DateTimeFormat(locale(), { ...options, timeZone }).format(new Date(at));
    } catch {
      return new Intl.DateTimeFormat(locale(), { ...options, timeZone: "UTC" }).format(new Date(at));
    }
  }
</script>

<div class="jb-preview" aria-live="polite">
  {#if asked.expression === ""}
    <p class="help">{em.previewNone()}</p>
  {:else if fires.isPending}
    <p class="help">{em.previewLoading()}</p>
  {:else if problem}
    <p class="k-field-msg">{problem}</p>
  {:else if fires.isError}
    <p class="help">{em.previewLater()}</p>
  {:else if !next}
    <p>{em.previewNever()}</p>
  {:else}
    <p>
      {em.previewNext({ time: when(next.fire_time, asked.zone) })}
      {#if asked.zone !== "UTC"}<span class="muted">{em.previewUtc({ time: when(next.fire_time, "UTC") })}</span>{/if}
    </p>
    {#if moved?.asked_local_time}
      <p>
        {when(moved.fire_time, asked.zone)}
        <span class="muted">{em.previewGap({ time: moved.asked_local_time.slice(11, 16) })}</span>
      </p>
    {/if}
  {/if}
</div>
