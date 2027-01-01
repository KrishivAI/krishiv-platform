<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- On every alert page until an alert can send a message: nobody may wait for one that never comes. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/alerts.ts";
</script>

<!-- The paragraph is inside the box so that its lines keep to the reading width. -->
<div class="k-callout k-callout--warn"><p>{m.notNotified()}</p></div>
