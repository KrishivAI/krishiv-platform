<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Add members: a person, team or service principal of the organization not in the workspace yet, with a role. The
     search is the principal picker over the organization, which any workspace admin may ask; it finds
     active people only, at most 20 at a time. -->
<script lang="ts">
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { kindWord, type Member } from "./members.ts";
  import { addable, PICKER_LIMIT, ROLES, roleWord } from "./model.ts";

  let {
    ws,
    members,
    putRole,
    refresh,
    onadded,
    onclose,
  }: {
    ws: string;
    members: readonly Member[];
    putRole: (principal: string, role: string) => Promise<unknown>;
    refresh: () => Promise<unknown>;
    onadded: (text: string) => void;
    onclose: () => void;
  } = $props();
  const id = $props.id();
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // One at a time, the form stays open for the next. The role is a second call; if only that fails, the form
  // says the membership stands.
  let q = $state("");
  let debounced = $state("");
  let chosen = $state("");
  let newRole = $state("viewer");
  let addError = $state("");
  let addField: HTMLElement | undefined = $state();
  $effect(() => {
    const value = q.trim();
    const timer = setTimeout(() => (debounced = value), 150);
    return () => clearTimeout(timer);
  });
  const search = createQuery(() => ({
    queryKey: keys.principalSearch(ws, debounced),
    queryFn: async () =>
      body(
        await api.GET("/api/v1/w/{ws}/principals", {
          params: { path: { ws }, query: { q: debounced, scope: "organization" } },
        }),
      ).items,
    enabled: debounced !== "",
  }));
  const choices = $derived(debounced === "" ? [] : addable(search.data ?? [], members));
  const full = $derived((search.data ?? []).length >= PICKER_LIMIT);
  const found = $derived.by(() => {
    if (debounced === "" || !search.isSuccess) return "";
    if (choices.length === 0) return full ? m.addNoneOfMany() : m.addNone();
    return full ? m.addFoundMany({ count: choices.length }) : m.addFound({ count: choices.length });
  });
  type Added = { principal: string; name: string; role: string };
  const add = createMutation(() => ({
    mutationFn: async ({ principal, role }: Added) => {
      const member = body(await api.POST("/api/v1/w/{ws}/members", { params: { path: { ws } }, body: { principal } }));
      try {
        await putRole(member.id, role);
        return { member };
      } catch (roleError) {
        return { member, roleError };
      }
    },
    onMutate: () => onadded(""),
    onSuccess: ({ member, roleError }) => {
      chosen = "";
      q = "";
      addField?.focus();
      if (roleError === undefined) onadded(m.added({ name: member.name }));
    },
    onSettled: refresh,
  }));
  const addTrouble = $derived.by(() => {
    if (add.isSuccess && add.data.roleError !== undefined)
      return {
        error: add.data.roleError,
        title: m.addRoleFailed({ name: add.data.member.name, reason: reason(add.data.roleError) }),
      };
    if (!add.isError || !add.variables) return undefined;
    const { name } = add.variables;
    if (add.error instanceof ApiError && add.error.status === 409) return { taken: m.addTaken({ name }) };
    return { error: add.error, title: m.addFailed({ name, reason: reason(add.error) }) };
  });
  function submitAdd(e: SubmitEvent) {
    e.preventDefault();
    const who = choices.find((p) => p.id === chosen);
    if (!who) {
      addError = m.addRequired();
      addField?.focus();
      return;
    }
    addError = "";
    add.mutate({ principal: who.id, name: who.name, role: newRole });
  }

  // The form opens on a click, so the field takes the focus as soon as it is there.
  $effect(() => addField?.focus());
</script>

<form class="k-card stack" onsubmit={submitAdd} aria-labelledby="{id}-a" novalidate>
  <h2 id="{id}-a">{m.addMembers()}</h2>
  {#if addTrouble?.taken}
    <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{addTrouble.taken}</div>
  {:else if addTrouble}
    <ErrorState error={addTrouble.error} title={addTrouble.title} />
  {/if}
  <div class="a-form-row">
    <div class="k-field" class:k-field--error={addError}>
      <label for="{id}-who">{m.addLabel()}</label>
      <input
        id="{id}-who"
        class="k-input"
        type="search"
        bind:this={addField}
        bind:value={q}
        oninput={() => (chosen = "")}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={addError ? "true" : undefined}
        aria-describedby={addError ? `${id}-who-e ${id}-who-h` : `${id}-who-h`}
      />
      <p class="help" id="{id}-who-h">{m.addHelp()}</p>
      {#if addError}<p class="k-field-msg" id="{id}-who-e">{addError}</p>{/if}
    </div>
    <div class="k-field">
      <label for="{id}-role">{m.addRole()}</label>
      <span class="k-select-wrap">
        <select id="{id}-role" class="k-select" bind:value={newRole}>
          {#each ROLES as r (r)}<option value={r}>{roleWord(r)}</option>{/each}
        </select><Icon name="cd" small />
      </span>
    </div>
  </div>
  {#if debounced !== "" && search.isPending}
    <Loading lines={1} />
  {:else if debounced !== "" && search.isError}
    <ErrorState error={search.error} onRetry={() => search.refetch()} />
  {/if}
  <p class="muted" role="status">{found}</p>
  {#if choices.length > 0}
    <fieldset class="a-choices">
      <legend class="k-label">{m.addChoices()}</legend>
      {#each choices as p (p.id)}
        <label class="k-check">
          <input type="radio" name="{id}-choice" value={p.id} bind:group={chosen} onchange={() => (addError = "")} />
          <span>{p.name} <span class="muted">{p.email ?? kindWord(p.kind)}</span></span>
        </label>
      {/each}
    </fieldset>
  {/if}
  <div class="a-actions">
    <button class="k-btn k-btn--primary" disabled={add.isPending}>{add.isPending ? m.adding() : m.add()}</button>
    <button type="button" class="k-btn" disabled={add.isPending} onclick={onclose}>
      {m.cancel()}
    </button>
  </div>
</form>
