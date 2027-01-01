<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When the query's job runs, as a link to that job. The job is read, so a schedule changed there is said as it is
     now; a job that is gone leaves the query free to be scheduled again. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { ApiError, workspaceIds } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { jobQuery } from "#lib/jobs/one.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import type { Made } from "./scheduled.ts";

  let { ws, made, ongone }: { ws: string; made: Made; ongone: () => void } = $props();

  // Taken once: the page shows each job with its own part. When the query is left or its job is gone, `made` is nothing
  // before this part is off the page, and a read that is told of something just then asks for the job's id again.
  const id = untrack(() => made.job);

  /** What the job's own pages call its workspace: the name, or the id once the name is not this workspace's. What one
   *  of them reads, changes or is refused then counts for the others. */
  const place = async (name: string, { ws: id }: Made) =>
    id === undefined || (await workspaceIds.idOf(name).catch(() => undefined)) === id ? name : id;
  let at = $state<string>();
  $effect(() => {
    let left = false;
    at = undefined;
    void place(ws, made).then((now) => left || (at = now));
    return () => (left = true);
  });
  // Read at every opening of the query, whatever another page read before: the job may be gone since.
  const job = createQuery(() => ({ ...jobQuery(at ?? ws, id), enabled: at !== undefined, staleTime: 0 }));
  $effect(() => {
    // What another page's read said is no news: the job may be there again.
    if (!job.isFetchedAfterMount || !(job.error instanceof ApiError && job.error.status === 404)) return;
    let left = false;
    const asked = at;
    // The name may have become another workspace's since: the job is then looked for where it is.
    void place(ws, made).then((now) => {
      if (left) return;
      if (now === asked) ongone();
      else at = now;
    });
    return () => (left = true);
  });
  const text = $derived.by(() => {
    if (!job.data) return repeatText(made.expression, locale());
    if (job.data.paused) return m.jobPaused();
    const expression = job.data.definition.triggers?.[0]?.expression;
    return expression ? repeatText(expression, locale()) : m.jobByHand();
  });
</script>

<a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws: at ?? made.ws ?? ws, job: made.job })}>{text}</a>
