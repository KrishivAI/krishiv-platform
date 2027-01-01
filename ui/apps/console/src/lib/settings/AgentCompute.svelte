<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The compute an agent's tools run on when neither the address nor the agent names one. Loaded when first opened.
     Someone else's change of it meanwhile is named beside the field; a change of the other settings is kept. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import * as o from "#lib/i18n/gen/settings-overview.ts";
  import * as m from "#lib/i18n/gen/settings.ts";
  import { type AgentSettingsAnswer, agentSettingsQuery, withCompute } from "#lib/settings/agent-settings.ts";
  import ComputeField from "#lib/settings/ComputeField.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";

  let { open = $bindable(false), ws }: { open?: boolean; ws: string } = $props();

  const client = useQueryClient();
  const settings = createQuery(() => agentSettingsQuery(ws));
  const of = (s: AgentSettingsAnswer | undefined) => s?.default_mcp_compute ?? "";
  let basis = $state.raw<AgentSettingsAnswer>();
  let chosen = $state("");
  let theirs = $state<string>();
  let error = $state("");
  $effect(() => {
    if (!open) return;
    untrack(() => {
      basis = settings.data;
      chosen = of(basis);
      theirs = undefined;
      error = "";
    });
  });

  const put = async (read: AgentSettingsAnswer, compute: string) =>
    body(
      await api.PUT("/api/v1/w/{ws}/settings/agents", {
        params: { path: { ws }, header: ifMatch(read.version) },
        body: withCompute(read, compute),
      }),
    );
  const save = createMutation(() => ({
    mutationFn: async ({ read, compute }: { read: AgentSettingsAnswer; compute: string }) => {
      try {
        return await put(read, compute);
      } catch (e) {
        if (!(e instanceof ApiError && e.status === 412)) throw e;
        const now = (await settings.refetch()).data;
        if (!now) throw e;
        basis = now;
        // Another of the settings changed, not this one: nobody's choice is lost.
        if (of(now) === of(read) || of(now) === compute) return put(now, compute);
        theirs = of(now);
        throw e;
      }
    },
    onSuccess: (set) => {
      client.setQueryData(agentSettingsQuery(ws).queryKey, set);
      open = false;
    },
    onError: (e: unknown) => {
      if (theirs !== undefined) return;
      error =
        e instanceof ApiError && e.status === 400
          ? e.message
          : m.failed({ reason: e instanceof Error ? e.message : String(e) });
    },
  }));
  function confirm() {
    error = "";
    theirs = undefined;
    if (!basis || chosen === of(basis)) open = false;
    else save.mutate({ read: basis, compute: chosen });
  }
</script>

<FormDialog bind:open title={o.agentCompute()} action={o.save()} busy={save.isPending} onsubmit={confirm}>
  <ComputeField
    {ws}
    label={o.agentCompute()}
    hint={o.agentComputeHelp()}
    stored={of(basis)}
    bind:chosen
    {theirs}
    {error}
  />
</FormDialog>
