<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!--
  @component
  The "download all" link of a truncated result. The other downloads are on the result's line (ResultActions).
-->
<script lang="ts">
  import * as m from "#lib/i18n/gen/downloads.ts";

  import { downloadHref, downloadName } from "./downloads.ts";

  let { workspace, statement, file }: { workspace?: string; statement: string; file?: string } = $props();
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- an API download (same-origin cookie, BP4), not a console route -->
<a href={downloadHref(workspace, statement, "csv")} download={downloadName(file, "csv")}>{m.downloadAll()}</a>
{m.downloadAllRefused()}
