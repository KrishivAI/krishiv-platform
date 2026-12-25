<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new compute policy, or the limits of one, with what it allows in words as it is typed. Whose policy it is cannot
     change. A change is saved against the version it was opened at; when someone else changed the policy, the form
     offers to load theirs. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import type { ComputeSize } from "#lib/computes/model.ts";
  import { sizeLine } from "#lib/computes/model.ts";
  import * as m from "#lib/i18n/gen/compute-policies.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import FieldRow from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    draftOf,
    type Field,
    limitsOf,
    offered,
    type Policy,
    problems,
    profilesOffered,
    profileWord,
    refusal,
    rules,
  } from "./model.ts";
  import { changePolicy, createPolicy, policiesKey } from "./queries.ts";
  import WhoPicker from "./WhoPicker.svelte";

  let {
    ws,
    sizes,
    policy,
    name = "",
    current,
    onclose,
    onsaved,
  }: {
    ws: string;
    /** The install's sizes, smallest first. */
    sizes: readonly ComputeSize[];
    /** The one to change; none for a new one. */
    policy?: Policy;
    /** Whose policy it is, for a change. */
    name?: string;
    /** The policy as the server has it now; undefined when it is gone. Throws when it cannot be read. */
    current?: () => Promise<Policy | undefined>;
    onclose: () => void;
    onsaved: (said: string) => void;
  } = $props();

  const client = useQueryClient();
  const id = $props.id();
  // svelte-ignore state_referenced_locally
  let base = $state.raw(policy);
  // svelte-ignore state_referenced_locally
  let d = $state(draftOf(policy));
  let who = $state.raw<{ id: string; name: string } | undefined>();
  let wrong = $state<Partial<Record<Field, string>>>({});
  let refused = $state.raw<{ text: string; stale: boolean } | undefined>();
  /** The last "Load the current version" could not read it: the draft is kept. */
  let unread = $state(false);
  let first: HTMLInputElement | undefined = $state();

  const order = $derived(sizes.map((s) => s.name));
  const sizeChoices = $derived(offered(order, base?.sizes_allowed));
  const largest = $derived(offered(order, base?.max_size == null ? [] : [base.max_size]));
  const subject = $derived(base ? name : (who?.name ?? ""));
  const preview = $derived(rules(limitsOf(d), order, locale()));

  const failed = (error: unknown) => {
    refused = refusal(error, !base, subject);
    // It may have been saved all the same: the list below shows it.
    void client.invalidateQueries({ queryKey: policiesKey(ws) });
  };
  const create = createMutation(() => ({
    mutationFn: (to: { id: string; name: string }) => createPolicy(ws, to.id, limitsOf(d)),
    onSuccess: (_: Policy, to: { id: string; name: string }) => onsaved(m.created({ name: to.name })),
    onError: failed,
  }));
  const change = createMutation(() => ({
    mutationFn: (to: Policy) => changePolicy(ws, to, limitsOf(d)),
    onSuccess: () => onsaved(m.saved({ name })),
    onError: failed,
  }));
  const busy = $derived(create.isPending || change.isPending);

  function submit() {
    refused = undefined;
    unread = false;
    wrong = problems(d);
    if (!base && !who) wrong.who = m.whoRequired();
    if (Object.keys(wrong).length > 0) return;
    if (base) change.mutate(base);
    else if (who) create.mutate(who);
  }

  async function reload() {
    unread = false;
    let now: Policy | undefined;
    try {
      now = await current?.();
    } catch {
      unread = true;
      return;
    }
    if (!now) return onclose();
    base = now;
    d = draftOf(now);
    wrong = {};
    refused = undefined;
    await tick();
    first?.focus();
  }
</script>

{#snippet text(field: "idleMin" | "idleMax" | "count", label: string, help?: string)}
  <FieldRow id="{id}-{field}" {label} {help} hint={m.emptyHint()} error={wrong[field]}>
    {#snippet control(at)}
      <input
        {...at}
        class="k-input"
        inputmode={field === "count" ? "numeric" : "decimal"}
        bind:value={d[field]}
        autocomplete="off"
      />
    {/snippet}
  </FieldRow>
{/snippet}

{#snippet checks(field: "sizes" | "profiles", label: string, items: string[], word: (item: string) => string)}
  {#if wrong[field]}<div class="k-field--error">
      <p class="k-field-msg" id="{id}-{field}-e">{wrong[field]}</p>
    </div>{/if}
  <div class="cp-checks" role="group" aria-label={label}>
    {#each items as item (item)}
      <label class="k-check">
        <input
          type="checkbox"
          value={item}
          bind:group={d[field]}
          aria-invalid={wrong[field] ? "true" : undefined}
          aria-describedby={wrong[field] ? `${id}-${field}-e` : undefined}
        />
        <span>{word(item)}</span>
      </label>
    {/each}
  </div>
{/snippet}

{#snippet notice()}
  {#if refused}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <div>
        <p>{refused.text}</p>
        {#if unread}<p>{m.loadFailed({ name })}</p>{/if}
        {#if refused.stale}<button type="button" class="k-btn" onclick={reload}>{m.loadCurrent()}</button>{/if}
      </div>
    </div>
  {/if}
{/snippet}

<FormDialog
  open
  wide
  title={base ? m.editTitle({ name }) : m.newTitle()}
  action={base ? (busy ? m.saving() : m.save()) : busy ? m.creating() : m.create()}
  {busy}
  onsubmit={submit}
  {onclose}
  notice={refused ? notice : undefined}
>
  {#if !base}<WhoPicker {ws} bind:chosen={who} wrong={who ? undefined : wrong.who} />{/if}
  <fieldset class="cp-limits">
    <legend>{m.sizesLegend()}</legend>
    <label class="k-check">
      <input type="checkbox" bind:this={first} bind:checked={d.onlySizes} /><span>{m.sizesOnly()}</span>
    </label>
    {#if d.onlySizes}
      {@render checks("sizes", m.sizesChoices(), sizeChoices, (s) => sizeLine(s, sizes, locale()))}
    {/if}
    <div class="cp-row">
      <div class="k-field">
        <label for="{id}-max">{m.maxSizeLabel()}</label>
        <span class="k-select-wrap">
          <select id="{id}-max" class="k-select" bind:value={d.maxSize}>
            <option value="">{m.maxSizeNone()}</option>
            {#each largest as s (s)}<option value={s}>{sizeLine(s, sizes, locale())}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      </div>
      {@render text("count", m.countLabel(), m.countHelp())}
    </div>
  </fieldset>
  <fieldset class="cp-limits">
    <legend>{m.idleLegend()}</legend>
    <div class="cp-row">
      {@render text("idleMin", m.idleMinLabel())}
      {@render text("idleMax", m.idleMaxLabel())}
    </div>
    <label class="k-check"><input type="checkbox" bind:checked={d.never} /><span>{m.neverLabel()}</span></label>
  </fieldset>
  <fieldset class="cp-limits">
    <legend>{m.profilesLegend()}</legend>
    <label class="k-check">
      <input type="checkbox" bind:checked={d.onlyProfiles} /><span>{m.profilesOnly()}</span>
    </label>
    {#if d.onlyProfiles}
      {@render checks("profiles", m.profilesChoices(), profilesOffered(base), profileWord)}
    {/if}
  </fieldset>
  <section class="cp-preview" aria-labelledby="{id}-p">
    <h3 id="{id}-p">{subject ? m.previewTitle({ name: subject }) : m.previewTitleNobody()}</h3>
    <ul class="cp-rules">
      {#each preview as line (line)}<li>{line}</li>{/each}
    </ul>
  </section>
</FormDialog>
