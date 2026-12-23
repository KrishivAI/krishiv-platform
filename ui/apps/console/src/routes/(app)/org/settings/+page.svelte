<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's settings, `/org/settings`: its name (a merge patch with `If-Match`) and product analytics,
     a form of its own (`org/Analytics.svelte`). What is typed keeps the version it was typed over, so a save after
     someone else's change is refused with `412` and says what they set. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { organizationQuery } from "#lib/frame/admin.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/orgsettings.ts";
  import Analytics from "#lib/org/Analytics.svelte";
  import { organizationNameProblem } from "#lib/org/model.ts";
  import "#lib/settings/settings.css";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const org = createQuery(() => organizationQuery());
  $effect(() => getLive()?.watch(["organization.renamed"]));
  const client = useQueryClient();
  const id = $props.id();
  const forbidden = $derived(org.error instanceof ApiError && org.error.status === 403);

  let edit = $state<{ text: string; version: number } | undefined>();
  let problem = $state("");
  let general = $state("");
  let done = $state("");
  let saved = $state<HTMLElement>();
  let nameInput = $state<HTMLInputElement>();

  const shown = $derived(edit?.text ?? org.data?.name ?? "");
  const changed = $derived(edit !== undefined && edit.text !== org.data?.name);

  function type(text: string) {
    edit = { text, version: edit?.version ?? org.data?.version ?? 0 };
    problem = "";
    done = "";
  }
  function discard() {
    edit = undefined;
    problem = "";
    general = "";
    done = "";
  }

  const save = createMutation(() => ({
    mutationFn: async ({ name, version }: { name: string; version: number }) =>
      body(await api.PATCH("/api/v1/org", { params: { header: ifMatch(version) }, body: { name } })),
  }));

  /** Says why the save was refused. A `412` reads the name again: the typed one is then based on that read, or gone
   * when they set the same. */
  async function refused(error: unknown, name: string) {
    if (error instanceof ApiError && error.status === 412) {
      const fresh = await org.refetch();
      if (fresh.isError || !fresh.data) {
        general = m.failed({ reason: error.message });
      } else if (fresh.data.name === name) {
        edit = undefined;
      } else {
        edit = { text: name, version: fresh.data.version };
        problem = m.stale({ value: fresh.data.name });
      }
    } else if (error instanceof ApiError && error.status === 400) {
      problem = error.message;
    } else {
      general = m.failed({ reason: error instanceof Error ? error.message : String(error) });
    }
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!edit || save.isPending) return;
    general = "";
    done = "";
    const name = edit.text.trim();
    problem = organizationNameProblem(name) ?? "";
    if (!problem) {
      try {
        if (name !== org.data?.name) {
          client.setQueryData(organizationQuery().queryKey, await save.mutateAsync({ name, version: edit.version }));
        }
        edit = undefined;
      } catch (error) {
        await refused(error, name);
      }
    }
    await tick(); // the field is enabled again, or what was saved is shown
    if (problem) {
      nameInput?.focus();
    } else if (!general) {
      done = m.saved();
      await tick(); // the Save button is disabled now: focus goes to what it did
      saved?.focus();
    }
  }
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro()}</p>
    </div>
  </div>
  {#if org.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if !org.data}
    <ErrorState read error={org.error} onRetry={() => org.refetch()} />
  {:else}
    <div class="stack s-form">
      <form class="stack" aria-label={m.formLabel()} novalidate onsubmit={submit}>
        {#if general}
          <div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{general}</div>
        {/if}
        <fieldset class="stack" disabled={save.isPending}>
          <section class="k-panel" aria-labelledby="{id}-g">
            <div class="k-panel-head"><h2 id="{id}-g">{m.general()}</h2></div>
            <div class="k-panel-body stack">
              <div class="k-field" class:k-field--error={problem}>
                <label for="{id}-name">{m.name()}</label>
                <input
                  id="{id}-name"
                  class="k-input"
                  bind:this={nameInput}
                  value={shown}
                  oninput={(e) => type(e.currentTarget.value)}
                  autocomplete="off"
                  spellcheck="false"
                  aria-invalid={problem ? "true" : undefined}
                  aria-describedby={problem ? `${id}-name-e ${id}-name-h` : `${id}-name-h`}
                />
                <p class="help" id="{id}-name-h">{m.nameHelp()}</p>
                {#if problem}<p class="k-field-msg" id="{id}-name-e">{problem}</p>{/if}
              </div>
            </div>
          </section>
        </fieldset>
        {#if done}
          <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
            <Icon name="check" />{done}
          </div>
        {/if}
        <div class="row">
          {#if changed}<span class="muted">{m.unsaved()}</span>{/if}
          <span class="spacer"></span>
          <button type="button" class="k-btn" disabled={!changed || save.isPending} onclick={discard}>
            {m.discard()}
          </button>
          <button class="k-btn k-btn--primary" disabled={!changed || save.isPending}>
            {save.isPending ? m.saving() : m.save()}
          </button>
        </div>
      </form>
      <Analytics />
    </div>
  {/if}
</div>
