<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Workspace settings, `/w/{ws}/settings` (wireframe settings.html): the name,
     the default compute and the personal schema quota, with one Save that
     sends what changed, each setting its own `PUT` with `If-Match`. A `412` reads the settings again, names the other
     person's value beside the field and keeps what was typed. A rename goes last: the address follows it. Workspace
     admins only: anyone else has no menu entry and reads "not found" (X8). What a plan sets (retention) has no route
     in phase 1 and is not shown. -->
<script lang="ts">
  import { COMPUTE_POLICIES_SERVED } from "#lib/compute-policies/served.ts";
  import { SECRETS_SERVED } from "#lib/secrets/served.ts";
  import { WEBHOOKS_SERVED } from "#lib/webhooks/served.ts";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { computesQuery, defaultComputeQuery } from "#lib/computes/queries.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/settings.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import MaintenancePanel from "#lib/maintenance/MaintenancePanel.svelte";
  import { keys } from "#lib/query.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import {
    type Field,
    parse,
    SETTING_FIELDS,
    SETTING_KEYS,
    type SettingField,
    settingsQuery,
    textOf,
    workspaceQuery,
  } from "#lib/settings/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import "#lib/settings/settings.css";

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  // A server that does not serve the report (404) names nothing: the page asks for itself.
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("settings") ?? false));
  const settings = createQuery(() => ({ ...settingsQuery(ws), enabled: allowed }));
  const workspace = createQuery(() => ({ ...workspaceQuery(ws), enabled: allowed }));
  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: allowed }));
  const client = useQueryClient();
  const id = $props.id();

  $effect(() => {
    if (!allowed) return;
    return getLive()?.watch(["workspace_setting.set", "workspace.renamed"]);
  });

  // What is typed, per field, with the version it is based on: a refresh from elsewhere moves the fields nobody has
  // touched and leaves these, so their Save meets the `412` the other change deserves.
  let edits = $state<Partial<Record<Field, { text: string; version: number }>>>({});
  let problems = $state<Partial<Record<Field, string>>>({});
  let general = $state("");
  let done = $state("");
  let saved = $state<HTMLElement>();

  const base = (f: Field): string =>
    f === "name" ? (workspace.data?.name ?? "") : textOf(f, settings.data?.[f].value);
  const version = (f: Field): number => (f === "name" ? workspace.data?.version : settings.data?.[f].version) ?? 0;
  const shown = (f: Field): string => edits[f]?.text ?? base(f);
  const changed = $derived(
    (["name", ...SETTING_FIELDS] as const).filter((f) => edits[f] !== undefined && edits[f]?.text !== base(f)),
  );
  // The default compute's options: those there are, and the one set when it is not among them.
  const computeItems = $derived(computes.data?.items ?? []);
  const computeName = (c: string) =>
    computeItems.find((x) => x.id === c)?.name ?? (computes.data ? m.computeGone({ compute: c }) : c);
  const orphan = $derived.by(() => {
    const c = shown("compute");
    return computes.data && c !== "" && !computeItems.some((x) => x.id === c) ? c : undefined;
  });

  function type(f: Field, text: string) {
    edits[f] = { text, version: edits[f]?.version ?? version(f) };
    delete problems[f];
    done = "";
  }
  function discard() {
    edits = {};
    problems = {};
    general = "";
    done = "";
  }

  const problemOf = (f: Field): string | undefined => {
    if (f === "name") return shown("name").trim() === "" ? m.nameRequired() : undefined;
    const parsed = parse(f, shown(f));
    return parsed.ok ? undefined : parsed.problem;
  };

  /** What a field's base reads as, for the line that says someone else changed it. */
  const spoken = (f: Field): string => {
    const text = base(f);
    if (f === "compute") return text === "" ? m.computeNone() : computeName(text);
    if (f === "quota" && text === "") return m.noLimit();
    return text;
  };

  async function put(f: SettingField, text: string, based: number) {
    const parsed = parse(f, text);
    if (!parsed.ok) throw new Error(parsed.problem);
    const set = body(
      await api.PUT("/api/v1/w/{ws}/settings/{key}", {
        params: { path: { ws, key: SETTING_KEYS[f] }, header: ifMatch(based) },
        body: { value: parsed.value },
      }),
    );
    client.setQueryData(settingsQuery(ws).queryKey, (old: typeof settings.data) => (old ? { ...old, [f]: set } : old));
    // The compute pickers start from the default compute: they read it again (frame-query.ts).
    if (f === "compute") await client.invalidateQueries({ queryKey: defaultComputeQuery(ws).queryKey });
  }

  /** What a refusal leaves at the field; true when there is nothing left to say or save. */
  async function refused(f: Field, error: unknown): Promise<boolean> {
    if (error instanceof ApiError && error.status === 412) {
      await (f === "name" ? workspace.refetch() : settings.refetch());
      const edit = edits[f];
      if (edit?.text === base(f)) {
        delete edits[f]; // they set what was typed here: nothing is left to save
        return true;
      }
      if (edit) edit.version = version(f);
      problems[f] = m.stale({ value: spoken(f) });
    } else if (f === "name" && error instanceof ApiError && error.status === 409) {
      problems.name = m.nameTaken({ name: shown("name").trim() });
    } else if (error instanceof ApiError && error.status === 400) {
      problems[f] = error.message;
    } else {
      general = m.failed({ reason: error instanceof Error ? error.message : String(error) });
    }
    return false;
  }

  // Each change is its own call: what saved stays saved and leaves the list, what was refused keeps its text.
  const save = createMutation(() => ({
    mutationFn: async (fields: readonly Field[]) => {
      let renamed: string | undefined;
      let failures = 0;
      for (const f of fields) {
        const edit = edits[f];
        if (!edit) continue;
        try {
          if (f === "name") {
            const name = edit.text.trim();
            body(
              await api.PATCH("/api/v1/org/workspaces/{ws}", {
                params: { path: { ws }, header: ifMatch(edit.version) },
                body: { name },
              }),
            );
            renamed = name;
          } else await put(f, edit.text, edit.version);
          delete edits[f];
        } catch (error) {
          if (error instanceof ApiError && error.status === 401) throw error; // the sign-in page takes over
          if (!(await refused(f, error))) failures++;
        }
      }
      return { renamed, failures };
    },
  }));

  // The first field with a message takes focus once the fields are no longer disabled: the save's pending state
  // reaches the page a task after its answer.
  let refusedIn = $state<HTMLFormElement>();
  $effect(() => {
    const form = refusedIn;
    if (!form || save.isPending) return;
    refusedIn = undefined;
    void tick().then(() => form.querySelector<HTMLElement>("[aria-invalid=true]")?.focus());
  });

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    const form = e.currentTarget as HTMLFormElement;
    general = "";
    done = "";
    problems = {};
    for (const f of changed) {
      const problem = problemOf(f);
      if (problem) problems[f] = problem;
    }
    if (Object.keys(problems).length === 0) {
      // The name last: the calls before it use this address.
      const fields = [...changed].sort((a, b) => Number(a === "name") - Number(b === "name"));
      const result = await save.mutateAsync(fields).catch(() => undefined);
      if (!result) return;
      if (result.renamed !== undefined) {
        await client.invalidateQueries({ queryKey: keys.workspaces() });
        await goto(resolve("/(app)/w/[ws]/settings", { ws: result.renamed }));
      }
      if (result.failures === 0) {
        done = m.saved();
        await tick(); // the Save button is disabled now: focus goes to what it did
        saved?.focus();
        return;
      }
    }
    refusedIn = form;
  }
</script>

<svelte:head>
  <title>{caps.isSuccess && !allowed ? st.notFoundTitle() : m.title()} · {frame.productName()}</title>
</svelte:head>

{#snippet input(f: Exclude<Field, "compute">, label: string, help: string, mode: "decimal" | "numeric" | undefined)}
  <div class="k-field" class:k-field--error={problems[f]}>
    <label for="{id}-{f}">{label}</label>
    <input
      id="{id}-{f}"
      class="k-input"
      inputmode={mode}
      autocomplete="off"
      value={shown(f)}
      oninput={(e) => type(f, e.currentTarget.value)}
      aria-invalid={problems[f] ? "true" : undefined}
      aria-describedby={problems[f] ? `${id}-${f}-h ${id}-${f}-e` : `${id}-${f}-h`}
    />
    <p class="help" id="{id}-{f}-h">{help}</p>
    {#if problems[f]}<p class="k-field-msg" id="{id}-{f}-e">{problems[f]}</p>{/if}
  </div>
{/snippet}

<div class="k-page">
  {#if caps.isPending}
    <Loading lines={5} />
  {:else if !allowed}
    <div class="k-page-head"><h1>{st.notFoundTitle()}</h1></div>
    <Empty title={st.notFoundTitle()} body={st.notFoundBody()} icon="sliders">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else}
    <div class="k-page-head">
      <div>
        <h1>{m.title()}</h1>
        <p class="sub">{m.intro({ ws })}</p>
      </div>
      <div class="actions">
        <a class="k-btn" href={resolve("/(app)/w/[ws]/settings/tags", { ws })}>
          <Icon name="layers" />{m.openTags()}
        </a>
        {#if SECRETS_SERVED}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/settings/secrets", { ws })}>
            <Icon name="key" />{m.openSecrets()}
          </a>
        {/if}
        {#if WEBHOOKS_SERVED}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/settings/webhooks", { ws })}>
            <Icon name="bell" />{m.openWebhooks()}
          </a>
        {/if}
        {#if COMPUTE_POLICIES_SERVED}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/settings/compute-policies", { ws })}>
            <Icon name="sliders" />{m.openPolicies()}
          </a>
        {/if}
      </div>
    </div>
    {#if settings.isPending || workspace.isPending}
      <Loading lines={5} />
    {:else if settings.isError || workspace.isError}
      <ErrorState
        read
        error={settings.error ?? workspace.error}
        onRetry={() => void Promise.all([settings.refetch(), workspace.refetch()])}
      />
    {:else}
      <form class="stack s-form" aria-label={m.formLabel()} novalidate onsubmit={submit}>
        {#if general}<div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{general}</div>{/if}
        <fieldset class="stack" disabled={save.isPending}>
          <section class="k-panel" aria-labelledby="{id}-g">
            <div class="k-panel-head"><h2 id="{id}-g">{m.general()}</h2></div>
            <div class="k-panel-body stack">
              {@render input("name", m.name(), m.nameHelp(), undefined)}
              <div class="k-field" class:k-field--error={problems.compute}>
                <label for="{id}-compute">{m.compute()}</label>
                <span class="k-select-wrap">
                  <select
                    id="{id}-compute"
                    class="k-select"
                    value={shown("compute")}
                    onchange={(e) => type("compute", e.currentTarget.value)}
                    aria-invalid={problems.compute ? "true" : undefined}
                    aria-describedby={problems.compute ? `${id}-compute-h ${id}-compute-e` : `${id}-compute-h`}
                  >
                    <option value="">{m.computeNone()}</option>
                    {#if !computes.data && shown("compute") !== ""}
                      <option value={shown("compute")}>{shown("compute")}</option>
                    {/if}
                    {#if orphan}<option value={orphan}>{m.computeGone({ compute: orphan })}</option>{/if}
                    {#each computeItems as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
                  </select>
                  <Icon name="cd" small />
                </span>
                <p class="help" id="{id}-compute-h">{m.computeHelp()}</p>
                {#if computes.isError && !computes.data}
                  <ErrorState error={computes.error} title={m.computesFailed()} onRetry={() => computes.refetch()} />
                {/if}
                {#if problems.compute}<p class="k-field-msg" id="{id}-compute-e">{problems.compute}</p>{/if}
              </div>
            </div>
          </section>
          <section class="k-panel" aria-labelledby="{id}-c">
            <div class="k-panel-head"><h2 id="{id}-c">{m.cost()}</h2></div>
            <div class="k-panel-body stack">
              {@render input("quota", m.quota(), m.quotaHelp(), "decimal")}
            </div>
          </section>
        </fieldset>
        {#if done}<div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
            <Icon name="check" />{done}
          </div>{/if}
        <div class="row">
          {#if changed.length > 0}<span class="muted">{m.unsaved({ count: changed.length })}</span>{/if}
          <span class="spacer"></span>
          <button class="k-btn" type="button" disabled={changed.length === 0 || save.isPending} onclick={discard}>
            {m.discard()}
          </button>
          <button class="k-btn k-btn--primary" type="submit" disabled={changed.length === 0 || save.isPending}>
            {save.isPending ? m.saving() : m.save()}
          </button>
        </div>
      </form>
      <MaintenancePanel {ws} />
    {/if}
  {/if}
</div>
