<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Asks before a change to a job that is not saved is lost. The form loads it when it has to ask. -->
<script lang="ts">
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/jobs-leave.ts";

  let { open = $bindable(), onleave }: { open: boolean; onleave: () => void } = $props();
</script>

<Confirm bind:open title={m.title()} action={m.leave()} dismiss={m.stay()} danger onconfirm={onleave}>
  <p>{m.body()}</p>
</Confirm>
