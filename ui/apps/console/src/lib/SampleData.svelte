<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The sample-data button for a server that does not serve `GET …/onboarding`: the setup page shows it in place of
     the steps. The install's own operation says how it goes; a `409` without a class of its own means the sample is
     there already. -->
<script lang="ts">
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/onboarding.ts";
  import { operationQuery, SAMPLE_QUERY, sampleInstallState } from "#lib/onboarding.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { ws, editor }: { ws: string; /** The SQL editor's address. */ editor: string } = $props();

  const install = createMutation(() => ({
    mutationFn: async () => body(await api.POST("/api/v1/w/{ws}/samples:install", { params: { path: { ws } } })),
  }));
  const operation = createQuery(() => operationQuery(ws, install.data));
  const state = $derived(sampleInstallState(install, operation));
  // What the install ended with, in the form an error answer has.
  const failure = $derived(install.error ?? operation.error ?? new ApiError(0, operation.data?.error ?? undefined));
</script>

<section class="stack">
  {#if state === "installing"}
    <p role="status" aria-busy="true">{m.sampleInstalling()}</p>
  {:else if state === "installed" || state === "present"}
    <p role="status"><Icon name="check" small /> {state === "installed" ? m.sampleInstalled() : m.samplePresent()}</p>
    <p>{m.sampleQuery()}</p>
    <pre class="k-code">{SAMPLE_QUERY}</pre>
  {:else}
    {#if state === "failed"}<ErrorState error={failure} title={m.sampleFailed()} />{/if}
    <div>
      <button class="k-btn k-btn--primary" onclick={() => install.mutate()}>
        {state === "failed" ? m.sampleRetry() : m.sampleLoad()}
      </button>
    </div>
  {/if}
  <p class="help">{m.sampleNote()}</p>
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- consolePath (nav.ts) made the address -->
  <div><a class="k-btn" href={editor}>{m.queryEditor()}</a></div>
</section>
