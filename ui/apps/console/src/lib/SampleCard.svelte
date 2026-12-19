<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Home's sample-data card, for a server without the onboarding route. Home loads it only then: its text is all of the
     setup page's, which the frame's 90 KB (U5) has no room for. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/onboarding.ts";
  import { consolePath } from "#lib/nav.ts";
  import SampleData from "#lib/SampleData.svelte";

  let { ws }: { ws: string } = $props();
</script>

<section class="k-card stack" aria-label={m.sampleLoad()}>
  <p>{m.notAvailable()}</p>
  <SampleData {ws} editor={consolePath(`/w/${encodeURIComponent(ws)}/sql`)} />
</section>
