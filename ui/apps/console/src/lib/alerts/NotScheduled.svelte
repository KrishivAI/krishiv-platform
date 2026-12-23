<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- On every alert page until the platform evaluates alerts on their schedule: a saved alert must not look watched. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/alerts.ts";
</script>

<!-- The paragraph is inside the box so that its lines keep to the reading width. -->
<div class="k-callout k-callout--warn"><p>{m.notScheduled()}</p></div>
