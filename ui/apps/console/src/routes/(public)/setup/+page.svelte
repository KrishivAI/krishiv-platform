<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- `/setup` without a code: a setup link that lost its end. Says what is missing and where the whole link comes from. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/setup.ts";
</script>

<svelte:head><title>{m.noCodeTitle()} · {frame.productName()}</title></svelte:head>
<AuthCard>
  <h1>{m.noCodeTitle()}</h1>
  <p>{m.noCodeBody()}</p>
  <a class="k-btn" href={resolve("/(public)/login")}>{m.signIn()}</a>
</AuthCard>
