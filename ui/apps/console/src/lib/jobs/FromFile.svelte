<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Fills a new job's name and first statement from a file of My files (`?file=`, Schedule in the SQL editor), and
     says how that went: in the page's live region (`note`), or here when it failed. The page loads it only for `?file=`, so the file code stays out of the page's size (U5). -->
<script lang="ts">
  import { untrack } from "svelte";
  import type { IdIn } from "#lib/computes/queries.ts";
  import * as em from "#lib/i18n/gen/jobs-file.ts";
  import { readFile } from "#lib/sql/files.ts";
  import { pathProblem, tabName } from "#lib/sql/saved.ts";
  import type { JobFormValues } from "./form.ts";

  let {
    ws,
    idIn,
    from,
    values = $bindable(),
    start = $bindable(),
    note = $bindable(),
  }: {
    ws: string;
    /** The workspace the job is saved in: the file is read there, whichever workspace has the name by then. */
    idIn: IdIn;
    from: string;
    values: JobFormValues;
    /** The form as it was before the person typed in it: what comes from the file belongs to that. */
    start: JobFormValues;
    note: string;
  } = $props();

  let failed = $state(false);
  $effect(() => {
    const [w, path] = [ws, from];
    let current = true;
    untrack(() => void fill(w, path, () => current));
    return () => void (current = false);
  });
  // What the person typed while the file was read stays.
  async function fill(w: string, path: string, current: () => boolean): Promise<void> {
    failed = false;
    note = em.fileReading({ name: tabName(path) });
    try {
      if (pathProblem(path)) throw new Error("not a path of My files");
      const { text } = await readFile(await idIn(w), path);
      if (!current()) return;
      if (values.name === "")
        values.name = start.name = tabName(path)
          .replace(/\.sql$/i, "")
          .slice(0, 128);
      const task = values.tasks[0];
      if (task?.kind === "sql" && task.statements.length === 1 && task.statements[0] === "") {
        task.statements = [text];
        if (start.tasks[0]) start.tasks[0].statements = [text];
        note = em.fileFilled({ name: tabName(path) });
      } else note = "";
    } catch {
      if (!current()) return;
      note = "";
      failed = true;
    }
  }
</script>

{#if failed}<p role="alert" class="k-callout k-callout--warn">
    {em.fileFailed({ name: tabName(from) })}
  </p>{/if}
