<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Fills a new job's name and first statement from a file of My files (`?file=`, Schedule in the SQL editor), and
     says how that went. The page loads it only for `?file=`, so the file code stays out of the page's size (U5). -->
<script lang="ts">
  import { untrack } from "svelte";
  import * as em from "#lib/i18n/gen/jobs-file.ts";
  import { readFile } from "#lib/sql/files.ts";
  import { pathProblem, tabName } from "#lib/sql/saved.ts";
  import type { JobFormValues } from "./form.ts";

  let { ws, from, values = $bindable() }: { ws: string; from: string; values: JobFormValues } = $props();

  let filling = $state<"reading" | "filled" | "failed">();
  $effect(() => {
    const [w, path] = [ws, from];
    let current = true;
    untrack(() => void fill(w, path, () => current));
    return () => void (current = false);
  });
  // What the person typed while the file was read stays.
  async function fill(w: string, path: string, current: () => boolean): Promise<void> {
    filling = "reading";
    try {
      if (pathProblem(path)) throw new Error("not a path of My files");
      const { text } = await readFile(w, path);
      if (!current()) return;
      if (values.name === "")
        values.name = tabName(path)
          .replace(/\.sql$/i, "")
          .slice(0, 128);
      const task = values.tasks[0];
      if (task?.kind === "sql" && task.statements.length === 1 && task.statements[0] === "") task.statements = [text];
      filling = "filled";
    } catch {
      if (current()) filling = "failed";
    }
  }
</script>

<p role="status" class="sub">
  {#if filling === "reading"}{em.fileReading({ name: tabName(from) })}
  {:else if filling === "filled"}{em.fileFilled({ name: tabName(from) })}{/if}
</p>
{#if filling === "failed"}<p role="alert" class="k-callout k-callout--warn">
    {em.fileFailed({ name: tabName(from) })}
  </p>{/if}
