<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Result sharing, on or off for the workspace. Switching it off ends every live share, which cannot be undone, so it asks
     first; it changes at once, apart from the form above. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/resultshare.ts";
  import { keys } from "#lib/query.ts";
  import { shareKeys } from "#lib/share/keys.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { ws }: { ws: string } = $props();
  const id = $props.id();
  const client = useQueryClient();
  const KEY = "results.sharing_enabled";
  const queryKey = $derived([...keys.settings(ws), KEY]);

  const setting = createQuery(() => ({
    queryKey,
    queryFn: async () => body(await api.GET("/api/v1/w/{ws}/settings/{key}", { params: { path: { ws, key: KEY } } })),
  }));
  const on = $derived(setting.data?.value !== false);
  let asking = $state(false);

  const save = createMutation(() => ({
    mutationFn: async (to: { value: boolean; version: number }) =>
      body(
        await api.PUT("/api/v1/w/{ws}/settings/{key}", {
          params: { path: { ws, key: KEY }, header: ifMatch(to.version) },
          body: { value: to.value },
        }),
      ),
    onSettled: () => {
      asking = false;
      void client.invalidateQueries({ queryKey: shareKeys.results(ws) });
      return client.invalidateQueries({ queryKey });
    },
  }));
  const problem = $derived.by(() => {
    const e = save.error;
    if (!e) return "";
    if (e instanceof ApiError && e.status === 412) return m.setStale();
    return m.setFailed({ reason: e.message });
  });
  const set = (value: boolean) => {
    if (setting.data) save.mutate({ value, version: setting.data.version });
  };
</script>

<section class="k-panel s-form apart" aria-labelledby="{id}-t">
  <div class="k-panel-head"><h2 id="{id}-t">{m.setTitle()}</h2></div>
  <div class="k-panel-body stack">
    {#if setting.isPending}
      <Loading lines={2} />
    {:else if setting.isError}
      <ErrorState read error={setting.error} onRetry={() => setting.refetch()} />
    {:else}
      <p role="status"><strong>{on ? m.setOn() : m.setOff()}</strong></p>
      <p class="muted">{m.setHelp()}</p>
      {#if problem}
        <div class="k-callout k-callout--err" role="alert">
          <Icon name="warn" />
          <p>{problem}</p>
        </div>
      {/if}
      <div>
        <button
          type="button"
          class="k-btn"
          disabled={save.isPending}
          onclick={() => {
            if (on) asking = true;
            else set(true);
          }}
        >
          {on ? m.setTurnOff() : m.setTurnOn()}
        </button>
      </div>
    {/if}
  </div>
</section>
<Confirm
  bind:open={asking}
  title={m.setConfirm()}
  action={m.setTurnOff()}
  danger
  busy={save.isPending}
  onconfirm={() => set(false)}
>
  <p>{m.setConfirmBody({ ws })}</p>
</Confirm>

<style>
  .apart {
    margin-top: var(--space-4);
  }
</style>
