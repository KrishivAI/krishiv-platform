<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Add people: a person, team or service principal of the organization not in the workspace yet, with a role. The
     search is the principal picker over the organization, which any workspace admin may ask; it finds
     active people only, at most 20 at a time. The dialog stays open for the next one and says who was added. -->
<script lang="ts">
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { kindWord, membersQuery } from "./members.ts";
  import { addable, PICKER_LIMIT, ROLES, roleWord } from "./model.ts";

  let {
    open = $bindable(false),
    ws,
    putRole,
    refresh,
  }: {
    open?: boolean;
    ws: string;
    putRole: (principal: string, role: string) => Promise<unknown>;
    refresh: () => Promise<unknown>;
  } = $props();
  const id = $props.id();
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // Everyone here, whatever the list behind shows: who is in already is not offered.
  const members = createQuery(() => ({ ...membersQuery(ws), enabled: open }));

  // One at a time, the form stays open for the next. The role is a second call; if only that fails, the form
  // says the membership stands.
  let q = $state("");
  let debounced = $state("");
  let chosen = $state("");
  let newRole = $state("viewer");
  let addError = $state("");
  let done = $state("");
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
  const choices = $derived(
    debounced === "" || !members.isSuccess ? [] : addable(search.data ?? [], members.data ?? []),
  );
  const full = $derived((search.data ?? []).length >= PICKER_LIMIT);
  const found = $derived.by(() => {
    if (debounced === "" || !search.isSuccess || !members.isSuccess) return "";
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
    onMutate: () => {
      done = "";
    },
    onSuccess: ({ member, roleError }) => {
      chosen = "";
      q = "";
      addField?.focus();
      if (roleError === undefined) done = m.added({ name: member.name });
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
  function submit() {
    const who = choices.find((p) => p.id === chosen);
    if (!who) {
      addError = m.addRequired();
      addField?.focus();
      return;
    }
    addError = "";
    add.mutate({ principal: who.id, name: who.name, role: newRole });
  }
</script>

<FormDialog
  bind:open
  title={m.addPeople()}
  action={add.isPending ? m.adding() : m.add()}
  busy={add.isPending}
  onsubmit={submit}
>
  {#if done}
    <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
  {/if}
  {#if addTrouble?.taken}
    <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{addTrouble.taken}</div>
  {:else if addTrouble}
    <ErrorState error={addTrouble.error} title={addTrouble.title} />
  {/if}
  <Field label={m.addLabel()} hint={m.addHelp()} error={addError}>
    {#snippet control(at)}
      <input
        class="k-input"
        type="search"
        {...at}
        bind:this={addField}
        bind:value={q}
        oninput={() => (chosen = "")}
        autocomplete="off"
        spellcheck="false"
      />
    {/snippet}
  </Field>
  {#if debounced !== "" && members.isError}
    <ErrorState read error={members.error} onRetry={() => members.refetch()} />
  {:else if debounced !== "" && search.isError}
    <ErrorState error={search.error} onRetry={() => search.refetch()} />
  {:else if debounced !== "" && (search.isPending || members.isPending)}
    <Loading lines={1} />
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
  <Field label={m.addRole()} short>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={newRole}>
          {#each ROLES as r (r)}<option value={r}>{roleWord(r)}</option>{/each}
        </select><Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
</FormDialog>
