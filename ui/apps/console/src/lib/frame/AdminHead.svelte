<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Admin area's header, in place of the workspace's name: "Admin", with the name of the organization or
     of the workspace (`ws`) where there are several, and the way back to the workspace. Apart from the frame, so
     a workspace page does not load it (U5's 90 KB). -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as a from "#lib/i18n/gen/admin.ts";
  import { areaOrganization } from "#lib/i18n/gen/frame.ts";
  import BackLink from "./BackLink.svelte";
  import { organizationQuery } from "./admin";
  import { severalWorkspaces } from "./several.svelte.ts";

  let { ws }: { ws?: string } = $props();
  const organization = createQuery(() => ({ ...organizationQuery(), enabled: ws === undefined }));
  const title = $derived.by(() => {
    if (severalWorkspaces() === false) return areaOrganization();
    if (ws !== undefined) return a.titleWorkspace({ ws });
    return organization.data ? a.title({ organization: organization.data.name }) : areaOrganization();
  });
</script>

<span class="k-area">{title}</span>
<BackLink />
