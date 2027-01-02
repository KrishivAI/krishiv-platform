<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new mask or row filter for a tag. A policy is never edited, so the form only creates.
     Where it blocks views, the form says which first, and creates it when it is sent again. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/tag-policies.ts";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import Affected from "./Affected.svelte";
  import { affectedBy, type AffectedViews, goOn } from "./affected.ts";
  import type { Tag } from "./model.ts";
  import {
    createRefusal,
    foundWrong,
    type NewTagPolicy,
    policyBody,
    type PolicyDraft,
    type PolicyProblems,
    policyProblems,
  } from "./policies.ts";
  import { createPolicy, policiesKey } from "./queries.ts";

  let { ws, tag, onclose, onsaved }: { ws: string; tag: Tag; onclose: () => void; onsaved: () => void } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const teams = createQuery(() => teamsQuery());
  const draft = $state<PolicyDraft>({ kind: "mask", value: "", expression: "", except: [] });
  let wrong = $state.raw<PolicyProblems>({});
  const masks = $derived(draft.kind === "mask");

  /** What the policy that was last sent would block. An edit makes it another policy, which is asked about again. */
  let shown = $state.raw<{ of: string; would: AffectedViews } | undefined>();
  const would = $derived(shown?.of === JSON.stringify(policyBody(draft, tag)) ? shown.would : undefined);

  const save = createMutation(() => ({
    mutationFn: async ({ policy, seen }: { policy: NewTagPolicy; seen: boolean }) => {
      const blocks = seen ? undefined : await affectedBy(ws, tag.id, { change: "create_policy", policy });
      if (!blocks) await createPolicy(ws, tag.id, policy);
      return blocks;
    },
    onSuccess: (blocks: AffectedViews | undefined, { policy }: { policy: NewTagPolicy; seen: boolean }) => {
      if (blocks) shown = { of: JSON.stringify(policy), would: blocks };
      else onsaved();
    },
    onError: (error: unknown) => {
      wrong = foundWrong(error);
      // The list shows a policy whose answer was lost.
      return client.invalidateQueries({ queryKey: policiesKey(ws, tag.id) });
    },
  }));
  const refused = $derived(save.isError ? createRefusal(save.error, tag.key) : "");

  function submit() {
    wrong = policyProblems(draft);
    if (Object.keys(wrong).length === 0) save.mutate({ policy: policyBody(draft, tag), seen: would !== undefined });
  }
</script>

<FormDialog
  open
  title={m.newTitle({ key: tag.key })}
  action={save.isPending ? m.saving() : would ? goOn() : m.create()}
  busy={save.isPending}
  onsubmit={submit}
  {onclose}
  {notice}
>
  <Radios
    label={m.kindLabel()}
    help={m.kindHelp()}
    options={[
      { value: "mask", label: m.mask() },
      { value: "row_filter", label: m.rowFilter() },
    ]}
    bind:value={draft.kind}
    disabled={save.isPending}
  />
  {#if tag.allowed_values.length > 0}
    <Field label={m.valueLabel()} help={m.valueHelp()} error={wrong.value}>
      {#snippet control(on)}
        <span class="k-select-wrap">
          <select class="k-select" {...on} bind:value={draft.value} disabled={save.isPending}>
            <option value="">{m.everyValue()}</option>
            {#each tag.allowed_values as v (v)}<option value={v}>{v}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
  {/if}
  <Field
    label={masks ? m.maskLabel() : m.filterLabel()}
    hint={masks ? m.maskHint() : m.filterHint()}
    help={masks ? m.maskHelp() : m.filterHelp()}
    error={wrong.expression}
  >
    {#snippet control(on)}
      <textarea
        class="k-textarea mono"
        rows="4"
        {...on}
        bind:value={draft.expression}
        readonly={save.isPending}
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"></textarea>
    {/snippet}
  </Field>
  {#if teams.isError}
    <p>{m.teamsUnread()}</p>
  {:else if teams.data && teams.data.length > 0}
    <fieldset class="tg-except" aria-describedby="{id}-help" disabled={save.isPending}>
      <legend>{m.exceptLabel()}</legend>
      <p class="muted" id="{id}-help">{m.exceptHelp()}</p>
      <div class="tg-teams">
        {#each teams.data as team (team.id)}
          <label class="k-check">
            <input
              type="checkbox"
              value={team.id}
              bind:group={draft.except}
              aria-invalid={wrong.except ? "true" : undefined}
              aria-describedby={wrong.except ? `${id}-except` : undefined}
            />
            <span>{team.name}</span>
          </label>
        {/each}
      </div>
      {#if wrong.except}<div class="k-field--error">
          <p class="k-field-msg" id="{id}-except">{wrong.except}</p>
        </div>{/if}
    </fieldset>
  {/if}
  {#if would}<Affected {would} />{/if}
</FormDialog>

{#snippet notice()}
  {#if refused}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <p>{refused}</p>
    </div>
  {:else}
    <div class="k-callout k-callout--warn">
      <Icon name="warn" />
      <p>{m.waiting()}</p>
    </div>
  {/if}
{/snippet}
