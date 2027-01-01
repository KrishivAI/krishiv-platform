<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The secrets a connection signs in with, for people who manage it: which are set and the secret each names, never a
     value. Replace takes another secret's name; one the connector can do without may be emptied. The change goes
     against the version now shown, and a change by someone else in between is read first, not written over. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/connectors.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { secretKey, secretLabel, serverProblems } from "./connection-values.ts";
  import { manifestQuery, type ManifestSecret } from "./connectors.ts";
  import type { Connection } from "./external.ts";
  import { catalogKeys as keys } from "./keys.ts";

  let { ws, connection }: { ws: string; connection: Connection } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  const manifest = createQuery(() => manifestQuery(ws, connection.kind));

  let slot = $state.raw<ManifestSecret>();
  let open = $state(false);
  let name = $state("");
  let sent = $state("");
  let empty = $state(false);

  const replace = createMutation(() => ({
    mutationFn: async ({ of, to }: { of: string; to: string }) =>
      body(
        await api.PATCH("/api/v1/w/{ws}/connections/{con}", {
          params: { path: { ws, con: connection.id }, header: ifMatch(connection.version) },
          body: { secret_refs: { [of]: to === "" ? null : to } },
        }),
      ),
    onSuccess: (saved: Connection) => {
      client.setQueryData(keys.connection(ws, saved.id), saved);
      open = false;
    },
    onError: (error) => {
      if (error instanceof ApiError && error.status === 412)
        void client.invalidateQueries({ queryKey: keys.connection(ws, connection.id) });
    },
  }));
  const stale = $derived(replace.error instanceof ApiError && replace.error.status === 412);
  const refused = $derived(
    slot ? serverProblems(replace.error, { [secretKey(slot.name)]: sent })[secretKey(slot.name)] : undefined,
  );
  const problem = $derived.by(() => {
    if (empty && name.trim() === "") return x.needSecret();
    return name.trim() === sent ? refused : undefined;
  });

  function ask(which: ManifestSecret) {
    slot = which;
    name = "";
    sent = "";
    empty = false;
    replace.reset();
    open = true;
  }
  async function submit() {
    if (!slot) return;
    const to = name.trim();
    empty = slot.required && to === "";
    if (empty) {
      await tick();
      document.getElementById(`${uid}-name`)?.focus();
      return;
    }
    sent = to;
    replace.mutate({ of: slot.name, to });
  }
  const standing = (of: string): string => {
    const named = connection.secret_refs[of];
    if (named === undefined) return m.secretNotSet();
    return named === null ? m.secretSet() : m.secretNamed({ name: named });
  };
</script>

{#if manifest.isPending}
  <Loading lines={2} />
{:else if manifest.isError}
  <ErrorState read error={manifest.error} onRetry={() => manifest.refetch()} />
{:else if manifest.data.secrets.length > 0}
  <section aria-labelledby="{uid}-title">
    <h2 id="{uid}-title">{m.secrets()}</h2>
    <ul>
      {#each manifest.data.secrets as of (of.name)}
        <li>
          <div>
            <strong>{secretLabel(of.name)}</strong>
            <span class="muted">{standing(of.name)}</span>
          </div>
          <button
            class="k-btn"
            type="button"
            aria-label={m.replaceNamed({ name: secretLabel(of.name) })}
            onclick={() => ask(of)}
          >
            {m.replace()}
          </button>
        </li>
      {/each}
    </ul>
  </section>
{/if}

{#if slot}
  {@const of = slot}
  <FormDialog bind:open title={m.replaceTitle()} action={m.replace()} busy={replace.isPending} onsubmit={submit}>
    <Field
      id="{uid}-name"
      label={secretLabel(of.name)}
      help={of.required ? x.fieldSecretHelp() : `${x.fieldSecretHelp()} ${m.replaceEmptyHelp()}`}
      error={problem}
    >
      {#snippet control(at)}
        <input
          class="k-input"
          type="text"
          autocomplete="off"
          autocapitalize="none"
          spellcheck="false"
          {...at}
          bind:value={name}
        />
      {/snippet}
    </Field>
    {#snippet notice()}
      {#if stale}
        <p class="k-field-msg" role="alert">{m.changedNone()}</p>
      {:else if replace.isError && refused === undefined}
        <ErrorState error={replace.error} title={m.replaceFailed()} />
      {/if}
    {/snippet}
  </FormDialog>
{/if}

<style>
  ul {
    max-width: var(--w-form);
    margin: var(--space-2) 0 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    justify-content: space-between;
    padding: var(--space-2) 0;
    border-bottom: 1px solid var(--border);
  }
  li > div {
    display: grid;
    min-width: 0;
    overflow-wrap: anywhere;
  }
</style>
