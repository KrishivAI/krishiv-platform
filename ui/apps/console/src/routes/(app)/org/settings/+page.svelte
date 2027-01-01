<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's settings, `/org/settings`: its name (a merge patch with `If-Match`) and product analytics
     (`org/Analytics.svelte`), one form with one save bar. Each is saved by calls of its own: what saved stays saved
     when another is refused. What is typed keeps the version it was typed over, so a save after
     someone else's change is refused with `412` and says what they set. -->
<script lang="ts">
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import PairHead from "#lib/frame/PairHead.svelte";
  import { organizationQuery } from "#lib/frame/organization.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/orgsettings.ts";
  import Analytics from "#lib/org/Analytics.svelte";
  import { organizationNameProblem } from "#lib/org/model.ts";
  import "#lib/settings/settings.css";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import SaveBar from "#lib/ui/SaveBar.svelte";

  const org = createQuery(() => organizationQuery());
  $effect(() => getLive()?.watch(["organization.renamed"]));
  const client = useQueryClient();
  const id = $props.id();
  const forbidden = $derived(org.error instanceof ApiError && org.error.status === 403);

  let edit = $state<{ text: string; version: number } | undefined>();
  let problem = $state("");
  let general = $state<string[]>([]);
  let done = $state("");
  let saved = $state<HTMLElement>();
  let busy = $state(false);
  let analytics = $state<ReturnType<typeof Analytics>>();
  let analyticsCount = $state(0);

  const shown = $derived(edit?.text ?? org.data?.name ?? "");
  const changed = $derived(edit !== undefined && edit.text !== org.data?.name);
  const count = $derived((changed ? 1 : 0) + analyticsCount);

  function type(text: string) {
    edit = { text, version: edit?.version ?? org.data?.version ?? 0 };
    problem = "";
    done = "";
  }
  async function discard() {
    const name = changed;
    const setting = analytics?.discard();
    edit = undefined;
    problem = "";
    general = [];
    done = "";
    await tick(); // the save bar is gone: focus goes to the first field that was changed
    document.getElementById(name ? `${id}-name` : (setting ?? ""))?.focus();
  }

  /** Says why the name was refused, at its field or as a failure returned. A `412` reads the name again: the typed one
   * is then based on that read, or gone when they set the same. */
  async function refused(error: unknown, name: string): Promise<string[]> {
    if (error instanceof ApiError && error.status === 412) {
      const fresh = await org.refetch();
      if (fresh.isError || !fresh.data) return [m.failed({ reason: error.message })];
      if (fresh.data.name === name) {
        edit = undefined;
      } else {
        edit = { text: name, version: fresh.data.version };
        problem = m.stale({ value: fresh.data.name });
      }
    } else if (error instanceof ApiError && error.status === 400) {
      problem = error.message;
    } else {
      return [m.failed({ reason: error instanceof Error ? error.message : String(error) })];
    }
    return [];
  }

  async function saveName(): Promise<string[]> {
    if (!edit) return [];
    const name = edit.text.trim();
    try {
      if (name !== org.data?.name) {
        const header = ifMatch(edit.version);
        const set = body(await api.PATCH("/api/v1/org", { params: { header }, body: { name } }));
        client.setQueryData(organizationQuery().queryKey, set);
      }
      edit = undefined;
    } catch (error) {
      if (error instanceof ApiError && error.status === 401) throw error; // the sign-in page takes over
      return refused(error, name);
    }
    return [];
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (busy || count === 0) return;
    const form = e.currentTarget as HTMLFormElement;
    general = [];
    done = "";
    problem = (changed && edit && organizationNameProblem(edit.text.trim())) || "";
    const valid = analytics?.check() ?? true;
    if (!problem && valid) {
      busy = true;
      try {
        const failures = [...(await saveName()), ...((await analytics?.save()) ?? [])];
        general = [...new Set(failures)];
      } catch {
        return; // signed out
      } finally {
        busy = false;
      }
    }
    await tick(); // the fields are enabled again, or what was saved is shown
    const invalid = form.querySelector<HTMLElement>("[aria-invalid=true]");
    if (invalid) {
      invalid.focus();
    } else if (general.length === 0) {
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
  <PairHead page="settings" side="org" title={m.title()} lead={m.lead()} help={m.help()} />
  {#if org.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty heading={2} title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if !org.data}
    <ErrorState read error={org.error} onRetry={() => org.refetch()} />
  {:else}
    <form class="stack s-form" aria-label={m.formLabel()} novalidate onsubmit={submit}>
      {#if general.length > 0}
        <div class="k-callout k-callout--err" role="alert">
          <Icon name="warn" />
          <div>
            {#each general as text (text)}<p>{text}</p>{/each}
          </div>
        </div>
      {/if}
      <fieldset class="k-flow" disabled={busy}>
        <section class="k-panel" aria-labelledby="{id}-g">
          <div class="k-panel-head"><h2 id="{id}-g">{m.general()}</h2></div>
          <div class="k-panel-body stack">
            <Field id="{id}-name" label={m.name()} help={m.nameHelp()} error={problem}>
              {#snippet control(at)}
                <input
                  class="k-input"
                  {...at}
                  value={shown}
                  oninput={(e) => type(e.currentTarget.value)}
                  autocomplete="off"
                  spellcheck="false"
                />
              {/snippet}
            </Field>
          </div>
        </section>
        <Analytics bind:this={analytics} bind:count={analyticsCount} ontype={() => (done = "")} />
      </fieldset>
      {#if done}
        <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
          <Icon name="check" />{done}
        </div>
      {/if}
      {#if count > 0 || busy}
        <SaveBar
          text={m.unsaved({ count })}
          save={busy ? m.saving() : m.save()}
          discard={m.discard()}
          {busy}
          ondiscard={discard}
        />
      {/if}
    </form>
  {/if}
</div>
