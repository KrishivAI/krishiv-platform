<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The two lists of who may sign in: people, and the teams they are in. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import * as m from "#lib/i18n/gen/peopletabs.ts";

  let { side }: { side: "people" | "teams" } = $props();
</script>

<a class="k-tab" href={resolve("/(app)/org/people")} aria-current={side === "people" ? "page" : undefined}>
  {m.people()}
</a>
<a class="k-tab" href={resolve("/(app)/org/teams")} aria-current={side === "teams" ? "page" : undefined}>
  {m.teams()}
</a>
