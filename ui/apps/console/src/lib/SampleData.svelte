<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The sample-data button, on Home and on the agent setup page. On Home (`brief`) it stands beside the main button, and
     what it says takes the row below. The install's own operation says how it goes; a `409` without a class of its own means the sample is
     there already, and so does the look at the catalog when the page opens: the button is only there without it, and
     only for a person who may create a catalog. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/onboarding.ts";
  import { operationQuery, SAMPLE_QUERY, sampleInstallState, sampleLoadedQuery, sampleRefused } from "#lib/sample.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    editor,
    quiet = false,
    brief = false,
  }: {
    ws: string;
    /** The SQL editor's address. */
    editor: string;
    /** The page has a main button of its own. */
    quiet?: boolean;
    /** Among other buttons, in a row that wraps. */
    brief?: boolean;
  } = $props();

  const client = useQueryClient();
  const install = createMutation(() => ({
    mutationFn: async () => body(await api.POST("/api/v1/w/{ws}/samples:install", { params: { path: { ws } } })),
    // A running install answers with its own operation again: one that could not be read is asked anew.
    onSuccess: (op) => client.invalidateQueries({ queryKey: keys.operation(ws, op.id) }),
  }));
  const operation = createQuery(() => operationQuery(ws, install.data));
  const loaded = createQuery(() => sampleLoadedQuery(ws));
  const state = $derived(sampleInstallState(install, operation, loaded));
  // Home draws this once the report is settled. Asking again on mount after a failed report would make it pending, take
  // this off the page and start over.
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  // The first answer is waited for, so the button does not come and go; a report that failed hides nothing.
  const asking = $derived(caps.isPending && caps.failureCount === 0);
  const refused = $derived(state === "absent" && sampleRefused(caps.data));
  // Kept for the next visit, whose own look at the catalog starts from it.
  $effect(() => {
    if (state === "installed") client.setQueryData(keys.sampleLoaded(ws), true);
  });
  // What the install ended with, in the form an error answer has.
  const failure = $derived(install.error ?? new ApiError(0, operation.data?.error ?? undefined));
</script>

<section class={brief ? "brief" : "stack"}>
  {#if state === "checking" || (state === "absent" && asking)}
    <Loading lines={1} />
  {:else if state === "installing"}
    <p role="status" aria-busy="true">{m.sampleInstalling()}</p>
  {:else if state === "installed" || state === "present"}
    <p role="status"><Icon name="check" small /> {state === "installed" ? m.sampleInstalled() : m.samplePresent()}</p>
    <p>{m.sampleQuery()}</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="k-code" tabindex="0" role="region" aria-label={m.sampleQuery()}>{SAMPLE_QUERY}</pre>
  {:else if refused}
    <p class="help">{m.sampleNoRight()}</p>
  {:else}
    {#if state === "failed"}<ErrorState error={failure} title={m.sampleFailed()} />{/if}
    {#if state === "unknown"}<ErrorState
        error={operation.error ?? failure}
        title={operation.error ? m.sampleUnknown() : m.sampleEndUnknown()}
      />{/if}
    <div class="go">
      <button class={["k-btn", !quiet && "k-btn--primary"]} onclick={() => install.mutate()}>
        {state === "absent" ? (brief ? m.sampleUse() : m.sampleLoad()) : m.sampleRetry()}
      </button>
    </div>
  {/if}
  {#if !brief || !refused}
    <p class="help">{m.sampleNote()}</p>
    <p class="help">{m.sampleLegal()}</p>
  {/if}
  {#if !brief || state === "installed" || state === "present"}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- consolePath (nav.ts) made the address -->
    <p><a href={editor}>{m.queryEditor()}</a></p>
  {/if}
</section>

<style>
  .brief {
    display: contents;
  }
  .brief > :global(:not(.go)) {
    flex: 1 0 100%;
    min-width: 0;
    max-width: 100%;
    margin: 0;
  }
</style>
