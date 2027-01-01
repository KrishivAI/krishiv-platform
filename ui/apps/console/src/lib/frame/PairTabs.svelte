<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The two sides of a page that the workspace and the organization both have (`PairHead.svelte`). -->
<script lang="ts" module>
  export { sides } from "#lib/i18n/gen/admin.ts";
</script>

<script lang="ts">
  import { resolve } from "$app/paths";
  import { sideInstallation, sideWorkspace } from "#lib/i18n/gen/admin.ts";
  import { trailInstallation, trailOrganization } from "#lib/i18n/gen/audit-trails.ts";

  let { page, side, ws }: { page: "audit" | "settings"; side: "workspace" | "org" | "installation"; ws: string } =
    $props();
</script>

<a
  class="k-tab"
  href={page === "audit" ? resolve("/(app)/w/[ws]/audit", { ws }) : resolve("/(app)/w/[ws]/settings/general", { ws })}
  aria-current={side === "workspace" ? "page" : undefined}
>
  {sideWorkspace()}
</a>
<a
  class="k-tab"
  href={page === "audit" ? resolve("/(app)/org/audit") : resolve("/(app)/org/settings")}
  aria-current={side === "org" ? "page" : undefined}
>
  {page === "audit" ? trailOrganization() : sideInstallation()}
</a>
{#if page === "audit"}
  <a
    class="k-tab"
    href="{resolve('/(app)/org/audit')}?trail=installation"
    aria-current={side === "installation" ? "page" : undefined}
  >
    {trailInstallation()}
  </a>
{/if}
