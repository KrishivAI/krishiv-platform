<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's sign-in settings, `/org/sign-in` ( section 3.3, wireframe signin-settings.html; identity
     section 6, section 6a): the identity providers, how people sign in, how long a session may be idle and the longest token
     lifetime. One Save sends what changed, each setting its own `PUT` with `If-Match`; a `412` names the other admin's
     value beside the field and keeps what was typed; a way to sign in that would lock an organization admin out is
     refused by the server and said. Not shown, as phase 1 has no route for them: the session's longest life, scopes
     people may give a token, two-step rules of their own, and joining by domain. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { keys } from "#lib/query.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/signin.ts";
  import {
    losesAdmins,
    METHODS,
    idleChoices,
    idleWord,
    methodWord,
    parse,
    SETTING_FIELDS,
    SETTING_KEYS,
    type SettingField,
    settingsQuery,
    textOf,
  } from "#lib/signin/model.ts";
  import Providers from "#lib/signin/Providers.svelte";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import "#lib/signin/signin.css";

  const settings = createQuery(() => settingsQuery());
  const client = useQueryClient();
  const id = $props.id();
  const forbidden = $derived(settings.error instanceof ApiError && settings.error.status === 403);

  $effect(() => {
    if (!settings.isSuccess) return;
    return getLive()?.watch(["oidc_provider.create", "oidc_provider.update", "oidc_provider.delete", "setting.update"]);
  });

  // `/me` carries the token lifetime cap that token forms offer: when `token.max_days` moves, by this page's save
  // or by another admin's `setting.update`, the caller's `/me` is read again.
  let tokenVersion: number | undefined;
  $effect(() => {
    const v = settings.data?.token.version;
    if (v === undefined) return;
    if (tokenVersion !== undefined && v !== tokenVersion)
      void client.invalidateQueries({ queryKey: keys.me(), exact: true });
    tokenVersion = v;
  });

  // What is typed, per field, with the version it is based on: a refresh from elsewhere moves the fields nobody has
  // touched and leaves these, so their Save meets the `412` the other change deserves.
  let edits = $state<Partial<Record<SettingField, { text: string; version: number }>>>({});
  let problems = $state<Partial<Record<SettingField, string>>>({});
  let general = $state("");
  let done = $state("");
  let saved = $state<HTMLElement>();

  const base = (f: SettingField): string => textOf(settings.data?.[f].value);
  const version = (f: SettingField): number => settings.data?.[f].version ?? 0;
  const shown = (f: SettingField): string => edits[f]?.text ?? base(f);
  const changed = $derived(SETTING_FIELDS.filter((f) => edits[f] !== undefined && edits[f]?.text !== base(f)));
  // The ways offered, and the one set when the console does not know it.
  const methods = $derived(
    (METHODS as readonly string[]).includes(base("methods")) || base("methods") === ""
      ? [...METHODS]
      : [...METHODS, base("methods")],
  );
  const methodHelp = (method: string): string | undefined => {
    if (method === "password_and_second_step") return m.methodPasswordHelp();
    if (method === "passkey_only") return m.methodPasskeyHelp();
    if (method === "oidc_only") return m.methodSsoHelp();
    return undefined;
  };

  function type(f: SettingField, text: string) {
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

  /** A setting's value in words. */
  function said(f: SettingField, value: string): string {
    if (f === "methods") return methodWord(value);
    return f === "idle" ? idleWord(Number(value)) : value;
  }

  /** What a refusal leaves at the field; true when there is nothing left to say or save. */
  async function refused(f: SettingField, error: unknown): Promise<boolean> {
    if (error instanceof ApiError && error.status === 412) {
      await settings.refetch();
      const edit = edits[f];
      if (edit?.text === base(f)) {
        delete edits[f]; // they set what was chosen here: nothing is left to save
        return true;
      }
      if (edit) edit.version = version(f);
      problems[f] = m.stale({ value: said(f, base(f)) });
    } else if (losesAdmins(error)) {
      problems[f] = m.losesAdmins({ reason: (error as ApiError).message });
    } else if (error instanceof ApiError && error.status === 400) {
      problems[f] = error.message;
    } else {
      general = m.failed({ reason: error instanceof Error ? error.message : String(error) });
    }
    return false;
  }

  // Each change is its own call: what saved stays saved and leaves the list, what was refused keeps its text.
  const save = createMutation(() => ({
    mutationFn: async (fields: readonly SettingField[]) => {
      let failures = 0;
      for (const f of fields) {
        const edit = edits[f];
        const parsed = edit && parse(f, edit.text);
        if (!edit || !parsed?.ok) continue;
        try {
          const set = body(
            await api.PUT("/api/v1/org/settings/{key}", {
              params: { path: { key: SETTING_KEYS[f] }, header: ifMatch(edit.version) },
              body: { value: parsed.value },
            }),
          );
          client.setQueryData(settingsQuery().queryKey, (old: typeof settings.data) =>
            old ? { ...old, [f]: set } : old,
          );
          delete edits[f];
        } catch (error) {
          if (error instanceof ApiError && error.status === 401) throw error; // the sign-in page takes over
          if (!(await refused(f, error))) failures++;
        }
      }
      return failures;
    },
  }));

  // The first field with a message takes focus once the fields are no longer disabled: the save's pending state
  // reaches the page a task after its answer.
  let refusedIn = $state<HTMLFormElement>();
  $effect(() => {
    const form = refusedIn;
    if (!form || save.isPending) return;
    refusedIn = undefined;
    void tick().then(() =>
      form
        .querySelector<HTMLElement>(
          "input[aria-invalid=true], select[aria-invalid=true], [role=radiogroup][aria-invalid=true] input:checked",
        )
        ?.focus(),
    );
  });

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    const form = e.currentTarget as HTMLFormElement;
    general = "";
    done = "";
    problems = {};
    for (const f of changed) {
      const parsed = parse(f, shown(f));
      if (!parsed.ok) problems[f] = parsed.problem;
    }
    if (Object.keys(problems).length === 0) {
      const failures = await save.mutateAsync(changed).catch(() => undefined);
      if (failures === undefined) return;
      if (failures === 0) {
        done = m.saved();
        await tick(); // the Save button is disabled now: focus goes to what it did
        saved?.focus();
        return;
      }
    }
    refusedIn = form;
  }
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

{#snippet input(f: "token", label: string, help: string)}
  <div class="k-field" class:k-field--error={problems[f]}>
    <label for="{id}-{f}">{label}</label>
    <input
      id="{id}-{f}"
      class="k-input"
      inputmode="numeric"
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
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro()}</p>
    </div>
  </div>
  {#if settings.isPending}
    <Loading lines={5} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if settings.isError}
    <ErrorState read error={settings.error} onRetry={() => settings.refetch()} />
  {:else}
    <div class="si-page stack">
      <Providers />
      <form class="stack" aria-label={m.formLabel()} novalidate onsubmit={submit}>
        {#if general}<div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{general}</div>{/if}
        <fieldset class="stack" disabled={save.isPending}>
          <section class="k-panel" aria-labelledby="{id}-m">
            <div class="k-panel-head"><h2 id="{id}-m">{m.methods()}</h2></div>
            <div
              class="k-panel-body stack"
              role="radiogroup"
              aria-labelledby="{id}-m"
              aria-invalid={problems.methods ? "true" : undefined}
              aria-describedby={problems.methods ? `${id}-methods-e` : undefined}
            >
              {#each methods as method (method)}
                {@const help = methodHelp(method)}
                <div class="si-method">
                  <label class="k-check">
                    <input
                      type="radio"
                      name="{id}-methods"
                      value={method}
                      checked={shown("methods") === method}
                      onchange={() => type("methods", method)}
                      aria-describedby={help ? `${id}-${method}-h` : undefined}
                    />
                    {methodWord(method)}
                  </label>
                  {#if help}<p class="muted" id="{id}-{method}-h">{help}</p>{/if}
                </div>
              {/each}
              {#if problems.methods}<p class="k-field-msg" id="{id}-methods-e">{problems.methods}</p>{/if}
            </div>
          </section>
          <section class="k-panel" aria-labelledby="{id}-l">
            <div class="k-panel-head"><h2 id="{id}-l">{m.limits()}</h2></div>
            <div class="k-panel-body stack">
              <div class="k-field" class:k-field--error={problems.idle}>
                <label for="{id}-idle">{m.idle()}</label>
                <select
                  id="{id}-idle"
                  class="k-select"
                  value={shown("idle")}
                  onchange={(e) => type("idle", e.currentTarget.value)}
                  aria-invalid={problems.idle ? "true" : undefined}
                  aria-describedby={problems.idle ? `${id}-idle-h ${id}-idle-e` : `${id}-idle-h`}
                >
                  {#each idleChoices(base("idle")) as minutes (minutes)}
                    <option value={String(minutes)}>{idleWord(minutes)}</option>
                  {/each}
                </select>
                <p class="help" id="{id}-idle-h">{m.idleHelp()}</p>
                {#if problems.idle}<p class="k-field-msg" id="{id}-idle-e">{problems.idle}</p>{/if}
              </div>
              {@render input("token", m.token(), m.tokenHelp())}
            </div>
          </section>
        </fieldset>
        {#if done}
          <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
            <Icon name="check" />{done}
          </div>
        {/if}
        <div class="row">
          {#if changed.length > 0}<span class="muted">{m.unsaved({ count: changed.length })}</span>{/if}
          <span class="spacer"></span>
          <button class="k-btn" type="button" disabled={changed.length === 0 || save.isPending} onclick={discard}>
            {m.discard()}
          </button>
          <button class="k-btn k-btn--primary" type="submit" disabled={changed.length === 0 || save.isPending}>
            {save.isPending ? m.saving() : m.saveChanges()}
          </button>
        </div>
      </form>
    </div>
  {/if}
</div>
