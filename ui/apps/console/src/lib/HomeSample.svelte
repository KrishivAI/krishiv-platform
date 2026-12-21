<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The sample data on Home, for a server without the onboarding route (0.1). Home loads it on demand: the first page
     stays within the frame's script budget. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/onboarding.ts";
  import { consolePath } from "#lib/nav.ts";
  import SampleData from "#lib/SampleData.svelte";

  const { ws }: { ws: string } = $props();
</script>

<section class="k-card stack" aria-label={m.sampleLoad()}>
  <p>{m.notAvailable()}</p>
  <SampleData {ws} editor={consolePath(`/w/${encodeURIComponent(ws)}/sql`)} />
</section>
