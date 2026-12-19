<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Home of a workspace: the frame's landing page. Its content (recent work) is UI1-11 (UI-G); until then it offers
     the sample data, the console's one way to it. -->
<script lang="ts">
  import { page } from "$app/state";
  import * as m from "#lib/i18n/gen/frame.ts";
  import * as ob from "#lib/i18n/gen/onboarding.ts";
  import { consolePath } from "#lib/nav.ts";
  import SampleData from "#lib/SampleData.svelte";

  const ws = $derived(page.params.ws ?? "");
</script>

<svelte:head><title>{m.menuHome()} · {page.params.ws} · {m.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{m.menuHome()}</h1></div>
  <section class="k-card stack" aria-label={ob.sampleLoad()}>
    <SampleData {ws} editor={consolePath(`/w/${encodeURIComponent(ws)}/sql`)} />
  </section>
</div>
