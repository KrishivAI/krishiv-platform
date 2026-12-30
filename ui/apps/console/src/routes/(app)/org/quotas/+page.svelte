<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's quotas, `/org/quotas`: the vCPUs running at once (a `PUT` with `If-Match`). What is typed keeps
     the version it was typed over, so a save after someone else's change is refused with `412` and says what they set.
     Where the plan sets the quotas the server refuses the save, and nothing served says so sooner. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/quotas.ts";
  import { limitText, parseLimit, quotasQuery } from "#lib/org/quotas.ts";
  import "#lib/settings/settings.css";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import SaveBar from "#lib/ui/SaveBar.svelte";

  const quotas = createQuery(() => quotasQuery());
  $effect(() => getLive()?.watch(["organization_quota.set"]));
  const client = useQueryClient();
  const id = $props.id();

  let edit = $state<{ text: string; version: number } | undefined>();
  let problem = $state("");
  let general = $state("");
  let done = $state("");
  /** From the click to the answer, dealt with. The mutation's own `isPending` ends a moment after its promise, and a
   * field still disabled then takes no focus. */
  let busy = $state(false);
  let saved = $state<HTMLElement>();
  let input = $state<HTMLInputElement>();

  const shown = $derived(edit?.text ?? limitText(quotas.data?.compute_vcpus));
  const changed = $derived(edit !== undefined && edit.text !== limitText(quotas.data?.compute_vcpus));

  function type(text: string) {
    edit = { text, version: edit?.version ?? quotas.data?.version ?? 0 };
    problem = "";
    done = "";
  }
  async function discard() {
    edit = undefined;
    problem = "";
    general = "";
    done = "";
    await tick(); // the save bar is gone: focus goes back to the field
    input?.focus();
  }

  const save = createMutation(() => ({
    mutationFn: async ({ limit, version }: { limit: number | null; version: number }) =>
      body(
        await api.PUT("/api/v1/org/quotas", { params: { header: ifMatch(version) }, body: { compute_vcpus: limit } }),
      ),
  }));

  /** Says why the save was refused. A `412` reads the limit again: the typed one is then based on that read, or gone
   * when they set the same. */
  async function refused(error: unknown, limit: number | null) {
    if (error instanceof ApiError && error.status === 412) {
      const fresh = await quotas.refetch();
      if (fresh.isError || !fresh.data) {
        general = m.failed({ reason: error.message });
      } else if (fresh.data.compute_vcpus === limit) {
        edit = undefined;
      } else {
        edit = { text: limitText(limit), version: fresh.data.version };
        const theirs = fresh.data.compute_vcpus;
        problem = theirs === null ? m.staleNone() : m.stale({ value: String(theirs) });
      }
    } else if (error instanceof ApiError && error.status === 400) {
      problem = error.message;
    } else if (error instanceof ApiError && error.status === 403) {
      general = m.refused();
    } else {
      general = m.failed({ reason: error instanceof Error ? error.message : String(error) });
    }
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!edit || busy) return;
    general = "";
    done = "";
    const limit = parseLimit(edit.text);
    problem = limit === undefined ? m.invalid() : "";
    if (limit !== undefined) {
      busy = true;
      try {
        if (limit !== quotas.data?.compute_vcpus) {
          client.setQueryData(quotasQuery().queryKey, await save.mutateAsync({ limit, version: edit.version }));
        }
        edit = undefined;
      } catch (error) {
        await refused(error, limit);
      } finally {
        busy = false;
      }
    }
    await tick(); // the field is enabled again, or what was saved is shown
    if (problem || general) {
      input?.focus();
    } else {
      done = m.saved();
      await tick(); // the save bar is gone: focus goes to what it did
      saved?.focus();
    }
  }
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  <PageHead title={m.title()} lead={m.lead()} help={m.help()} />
  {#if quotas.isPending}
    <Loading lines={4} />
  {:else if !quotas.data}
    <ErrorState read error={quotas.error} onRetry={() => quotas.refetch()} />
  {:else}
    <form class="stack s-form k-measure" aria-label={m.formLabel()} novalidate onsubmit={submit}>
      {#if general}
        <div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{general}</div>
      {/if}
      <fieldset class="stack" disabled={busy}>
        <section class="k-panel" aria-labelledby="{id}-c">
          <div class="k-panel-head"><h2 id="{id}-c">{m.compute()}</h2></div>
          <div class="k-panel-body stack">
            <Field id="{id}-vcpus" label={m.vcpus()} help={m.vcpusHelp()} error={problem}>
              {#snippet control(at)}
                <input
                  class="k-input"
                  {...at}
                  bind:this={input}
                  value={shown}
                  oninput={(e) => type(e.currentTarget.value)}
                  inputmode="numeric"
                  placeholder={m.none()}
                  autocomplete="off"
                />
              {/snippet}
            </Field>
          </div>
        </section>
      </fieldset>
      {#if done}
        <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
          <Icon name="check" />{done}
        </div>
      {/if}
      {#if changed || busy}
        <SaveBar
          text={m.unsaved()}
          save={busy ? m.saving() : m.save()}
          discard={m.discard()}
          {busy}
          ondiscard={discard}
        />
      {/if}
    </form>
  {/if}
</div>
