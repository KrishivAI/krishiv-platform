<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new budget, or a change of one. New asks for what it counts, the amount and what happens then; the rest has good
     defaults, and Change shows it. It is named after what it counts, and asks for a name only when that one is taken. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/budgetform.ts";
  import { workspacesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import {
    amountOf,
    changeBudget,
    createBudget,
    createOf,
    draftOf,
    type Field as Wrong,
    mayStop,
    nameFor,
    patchOf,
    problems,
    refusal,
    scopeOf,
  } from "./budget-form.ts";
  import { type Budget, budgetsQuery, budgetStatusQuery } from "./budget-queries.ts";
  import { usageKeys } from "./keys.ts";

  let {
    ws,
    budget,
    cost = false,
    onclose,
  }: { ws: string; budget?: Budget; cost?: boolean; onclose: () => void } = $props();

  const client = useQueryClient();
  // The window is made anew for each opening.
  // svelte-ignore state_referenced_locally
  let of = $state.raw(budget);
  // svelte-ignore state_referenced_locally
  let d = $state(draftOf(budget));
  let open = $state(true);
  let wrong = $state<Partial<Record<Wrong, string>>>({});

  const spaces = createQuery(workspacesQuery);
  const teams = createQuery(() => ({ ...teamsQuery(), enabled: !budget }));
  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: !budget }));
  const tags = createQuery(() => ({
    queryKey: usageKeys.costTags(),
    queryFn: async () => body(await api.GET("/api/v1/org/cost-tags")),
    enabled: !budget,
  }));
  const status = createQuery(() => ({ ...budgetStatusQuery(ws, budget?.id ?? ""), enabled: budget !== undefined }));

  const everything = $derived(spaces.data?.items.find((w) => w.id === ws || w.name === ws)?.name ?? ws);
  // Computes of one's own that are only registered here are not metered, so a budget would count nothing of them.
  const metered = $derived((computes.data?.items ?? []).filter((c) => c.backend !== "registered" && c.kind !== "job"));
  const keys = $derived([...new Set([...(tags.data?.keys.map((k) => k.key) ?? []), ...(tags.data?.built_in ?? [])])]);
  const kind = $derived(of?.scope.kind ?? scopeOf(d).kind);
  const unit = $derived(of?.unit ?? d.unit);
  const amount = $derived(amountOf(d.amount));
  /** Used up at the amount as typed: saving it with "Stop" stops queries at once. */
  const stopsNow = $derived(
    d.stops && mayStop(kind) && amount !== undefined && status.data?.spent != null && status.data.spent >= amount,
  );

  function named(): string {
    const id = d.scope.slice(d.scope.indexOf(":") + 1);
    const chosen = [...(teams.data ?? []), ...metered].find((x) => x.id === id);
    return nameFor(d, chosen?.name ?? everything);
  }
  // The name that was taken, from then on in a field.
  let asksName = $state(false);

  const save = createMutation(() => ({
    mutationFn: async (name: string) => {
      if (of) await changeBudget(ws, of.id, of.version, patchOf(d, of.scope.kind));
      else await createBudget(ws, createOf(d, name));
    },
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: usageKeys.budgets(ws) });
      open = false;
    },
    onError: (error: unknown, name: string) => {
      if (of || asksName || !(error instanceof ApiError) || error.status !== 409) return;
      d.name = name;
      asksName = true;
    },
  }));
  const refused = $derived(save.isError ? refusal(save.error, save.variables) : undefined);
  const taken = $derived(save.error instanceof ApiError && save.error.status === 409 ? refused?.text : undefined);

  function submit() {
    wrong = problems(d, of !== undefined || asksName);
    if (Object.keys(wrong).length > 0) return;
    save.mutate(of || asksName ? d.name.trim() : named());
  }

  // Someone else changed it: the values as they are now, or nothing to change when it is gone.
  let loadError = $state.raw<unknown>();
  async function reload() {
    loadError = undefined;
    try {
      const all = await client.fetchQuery({ ...budgetsQuery(ws), staleTime: 0 });
      const now = all.find((b) => b.id === of?.id);
      if (!now) return onclose();
      of = now;
      d = draftOf(now);
      wrong = {};
      save.reset();
    } catch (error) {
      loadError = error;
    }
  }
</script>

<FormDialog
  bind:open
  look="small"
  title={budget ? m.changeTitle({ name: budget.name }) : m.newTitle()}
  action={m.save()}
  busy={save.isPending}
  locked={save.isPending}
  onsubmit={submit}
  {onclose}
>
  {#if of || asksName}
    <Field label={m.name()} error={wrong.name || taken || undefined}>
      {#snippet control(at)}<input class="k-input" {...at} bind:value={d.name} autocomplete="off" />{/snippet}
    </Field>
  {/if}
  {#if !of}
    <Field label={m.scope()} hint={teams.isError || computes.isError ? m.listFailed() : undefined}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} bind:value={d.scope}>
            <option value="workspace">{m.scopeEverything({ name: everything })}</option>
            {#if teams.data?.length}
              <optgroup label={m.teams()}>
                {#each teams.data as t (t.id)}<option value="team:{t.id}">{t.name}</option>{/each}
              </optgroup>
            {/if}
            {#if metered.length > 0}
              <optgroup label={m.computes()}>
                {#each metered as c (c.id)}<option value="compute:{c.id}">{c.name}</option>{/each}
              </optgroup>
            {/if}
            {#if keys.length > 0}
              <optgroup label={m.tags()}>
                {#each keys as k (k)}<option value="tag:{k}">{k}</option>{/each}
              </optgroup>
            {/if}
          </select><Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
    {#if kind === "tag"}
      <Field label={m.value()} error={wrong.value}>
        {#snippet control(at)}<input class="k-input" {...at} bind:value={d.tagValue} autocomplete="off" />{/snippet}
      </Field>
    {/if}
    {#if cost}
      <Radios
        label={m.unit()}
        options={[
          { value: "core_hours", label: m.unitHours() },
          { value: "cost", label: m.unitCost() },
        ]}
        bind:value={d.unit}
      />
    {/if}
  {/if}
  <Field
    label={unit === "cost" ? m.amountCost() : m.amountHours()}
    help={unit === "cost" ? m.amountCostHelp() : undefined}
    error={wrong.amount}
  >
    {#snippet control(at)}
      <input class="k-input" {...at} bind:value={d.amount} inputmode="numeric" autocomplete="off" />
    {/snippet}
  </Field>
  {#if mayStop(kind)}
    <Radios
      label={m.whenUsed()}
      help={m.whenHelp()}
      options={[
        { value: "keep", label: m.keeps(), line: m.keepsLine() },
        { value: "stop", label: m.stops(), line: m.stopsLine() },
      ]}
      bind:value={() => (d.stops ? "stop" : "keep"), (chosen) => (d.stops = chosen === "stop")}
    />
  {/if}
  {#if of}
    <Field label={m.thresholds()} hint={m.thresholdsHelp()} error={wrong.thresholds}>
      {#snippet control(at)}<input class="k-input" {...at} bind:value={d.thresholds} autocomplete="off" />{/snippet}
    </Field>
    <div>
      <label class="k-check"><input type="checkbox" bind:checked={d.forecast} />{m.forecast()}</label>
      <label class="k-check"><input type="checkbox" bind:checked={d.anomaly} />{m.anomaly()}</label>
    </div>
  {/if}
  {#snippet notice()}
    {#if refused?.stale}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <div>
          <p>{loadError === undefined ? refused.text : m.loadFailed({ reason: String(loadError) })}</p>
          <button type="button" class="k-btn" onclick={() => void reload()}>{m.loadCurrent()}</button>
        </div>
      </div>
    {:else if save.isError && !taken}
      <ErrorState error={save.error} title={m.saveFailed()} detail={refused?.text} />
    {:else if stopsNow}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>{m.stopsNow()}</p>
      </div>
    {/if}
  {/snippet}
</FormDialog>
