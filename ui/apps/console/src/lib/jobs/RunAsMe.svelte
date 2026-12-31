<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Asks before a job that runs as someone else is saved to run as the person who saves it. -->
<script lang="ts">
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/jobs-run-as.ts";

  let {
    open = $bindable(),
    who,
    busy,
    onconfirm,
  }: {
    open: boolean;
    /** Whom it runs as now. */
    who: string;
    busy: boolean;
    onconfirm: () => void;
  } = $props();
</script>

<Confirm bind:open title={m.title()} action={m.action()} {busy} {onconfirm}>
  <p>{m.body({ who })}</p>
</Confirm>
