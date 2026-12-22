<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The changed parts of a job's definition between two runs, each with its line diff (Compare runs). -->
<script lang="ts">
  import * as cm from "#lib/i18n/gen/jobs-comparison.ts";
  import type { Difference } from "./compare.ts";
  import { fieldOf, lineDiff, valueLines } from "./diff.ts";

  const { differences }: { differences: readonly Difference[] } = $props();
  const fieldText = (field: string) => {
    const f = fieldOf(field);
    if (f.kind === "parameter") return cm.fieldParameter({ name: f.name });
    if (f.kind === "job") return f.name;
    return f.part ? cm.fieldTaskPart({ task: f.task, part: f.part }) : cm.fieldTask({ task: f.task });
  };
</script>

{#each differences as d (d.field)}
  <div class="jc-change">
    <h3>{fieldText(d.field)}</h3>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre
      class="k-diff"
      tabindex="0"
      role="region"
      aria-label={cm.diffLabel({
        field: fieldText(d.field),
      })}>{#each lineDiff(valueLines(d.a), valueLines(d.b)) as l, i (i)}<span class={l.kind}>{l.text}</span
        >{/each}</pre>
  </div>
{/each}
