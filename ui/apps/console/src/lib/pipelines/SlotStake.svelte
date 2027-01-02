<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What the replication slots of a pipeline hold back now, and when changes are lost. -->
<script lang="ts">
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/pipelines-slots.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/live.ts";
  import type { SlotAtStake } from "./slots.ts";

  let { slots }: { slots: SlotAtStake[] } = $props();

  const now = Date.now();
  const lines = $derived(
    slots
      .map((s) =>
        [
          ...(s.held === undefined ? [] : [m.held({ bytes: dataBytes(s.held, locale()) })]),
          ...(s.lossAt === undefined ? [] : [m.lossAt({ time: startedText(s.lossAt, now, locale()) })]),
        ].join(" "),
      )
      .filter((line) => line !== ""),
  );
</script>

{#each lines as line, i (i)}<p>{line}</p>{/each}
