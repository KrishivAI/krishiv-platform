<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Admin area's header, in place of the workspace's name: "Admin · {organization}" and the way back to the
     workspace. Apart from the frame, so a workspace page does not load it (U5's 90 KB). -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as a from "#lib/i18n/gen/admin.ts";
  import { areaOrganization } from "#lib/i18n/gen/frame.ts";
  import BackLink from "./BackLink.svelte";
  import { organizationQuery } from "./admin";

  const organization = createQuery(organizationQuery);
</script>

<span class="k-area">
  {organization.data ? a.title({ organization: organization.data.name }) : areaOrganization()}
</span>
<BackLink />
