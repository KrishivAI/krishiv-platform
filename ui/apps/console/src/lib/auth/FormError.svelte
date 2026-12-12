<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- A failed sign-in call under its form: one sentence (errors.ts), and the support id when it is not the person's
     own mistake. Announced as an alert. `invalid` is the page's sentence for a `400` that names no field. -->
<script lang="ts">
  import SupportId from "#lib/states/SupportId.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { signInError, supportIdOf, type Credential } from "./errors";

  let {
    error,
    credential = "password",
    invalid,
  }: { error: unknown; credential?: Credential; invalid?: string } = $props();
  const supportId = $derived(supportIdOf(error));
</script>

<div class="k-callout k-callout--err" role="alert">
  <Icon name="err" />
  <div>
    <p>{signInError(error, credential, invalid)}</p>
    {#if supportId}<SupportId id={supportId} />{/if}
  </div>
</div>
