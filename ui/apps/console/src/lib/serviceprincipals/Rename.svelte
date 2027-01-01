<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Rename a service account: the name only, based on the version read when the window opened. A `412` reads it again,
     says so and bases the typed name, which stays, on that read. Each opening is a window of its own; a save that ends
     after its window was closed hands its answer to the page, which gives it to the next one (`saved`). -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/serviceprincipals.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { nameProblem, nameRefusal, type ServicePrincipal, servicePrincipalQuery } from "./model.ts";

  interface Props {
    account: ServicePrincipal;
    /** What an earlier window's save answered: this one saves on top of it, not of the read before. */
    saved: ServicePrincipal | undefined;
    onrenamed: (updated: ServicePrincipal) => void;
    onclose: () => void;
  }
  let { account, saved, onrenamed, onclose }: Props = $props();

  const client = useQueryClient();
  const start = untrack(() => account);
  let open = $state(true);
  let read = $state.raw(start);
  const base = $derived(saved?.id === read.id && saved.version > read.version ? saved : read);
  let name = $state(start.name);
  let problem = $state("");
  let stale = $state(false);

  type Rename = { one: ServicePrincipal; name: string };
  const rename = createMutation(() => ({
    mutationFn: async (to: Rename) =>
      body(
        await api.PATCH("/api/v1/org/service-principals/{service_principal}", {
          params: { path: { service_principal: to.one.id }, header: ifMatch(to.one.version) },
          body: { name: to.name },
        }),
      ),
    onMutate: () => {
      stale = false;
    },
    onSuccess: (updated: ServicePrincipal) => {
      client.setQueryData(keys.servicePrincipal(updated.id), updated);
      open = false;
      onrenamed(updated);
    },
    onError: async (error: unknown) => {
      if (!(error instanceof ApiError && error.status === 412)) return;
      stale = true;
      try {
        read = await client.fetchQuery({ ...servicePrincipalQuery(start.id), staleTime: 0 });
      } catch {
        // Not read again: the next save sends the old version and is refused the same way.
      }
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
  }));

  const refused = $derived(rename.isError ? nameRefusal(rename.error, rename.variables?.name ?? "") : undefined);
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  function submit() {
    problem = nameProblem(name) ?? "";
    if (problem) return;
    if (name.trim() === base.name) open = false;
    else rename.mutate({ one: base, name: name.trim() });
  }
</script>

<FormDialog
  bind:open
  title={m.rename()}
  action={rename.isPending ? m.saving() : m.save()}
  busy={rename.isPending}
  onsubmit={submit}
  {onclose}
>
  {#snippet notice()}
    {#if stale}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />{m.renameStale({ name: base.name })}
      </div>
    {:else if refused}
      <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
    {:else if rename.isError}
      <ErrorState error={rename.error} title={m.renameFailed({ reason: reason(rename.error) })} />
    {/if}
  {/snippet}
  <Field label={m.renameLabel()} help={m.nameHelp()} error={problem}>
    {#snippet control(at)}<input class="k-input" {...at} bind:value={name} autocomplete="off" />{/snippet}
  </Field>
</FormDialog>
