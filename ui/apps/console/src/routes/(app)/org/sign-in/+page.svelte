<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How people sign in, `/org/sign-in`, a narrow form as drawn: the way in, when a session without use ends and how long
     a token may work. Save sends only what changed, each setting its own `PUT` with `If-Match`; a `412` names the other
     admin's value at the field and keeps the choice made here; a way in that would lock an organization admin out is
     refused by the server and said. What a way asks of the admins shows when it is chosen. Which second steps people may
     use is closed under the ways, and only there for a password, the one way it applies to. The company's sign-in
     (single sign-on) stands under the form, as each change of it is saved by itself. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { backTo } from "#lib/frame/back-to.ts";
  import { workspacesQuery } from "#lib/session.ts";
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
    SECOND_STEPS,
    secondStepLine,
    SETTING_FIELDS,
    SETTING_KEYS,
    type SettingField,
    settingsQuery,
    stepsOf,
    stepsText,
    stepWord,
    textOf,
    tokenChoices,
  } from "#lib/signin/model.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import "#lib/signin/signin.css";

  const settings = createQuery(() => settingsQuery());
  const client = useQueryClient();
  const id = $props.id();
  const spaces = createQuery(() => workspacesQuery());
  const back = $derived.by(() => {
    const ws = backTo(spaces.data);
    return {
      href: ws === undefined ? resolve("/(app)/org") : resolve("/(app)/w/[ws]/settings", { ws }),
      label: frame.areaOrganization(),
    };
  });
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
  let stepsOpen = $state(false);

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
  /** The second steps apply to this way only; under another one they are neither shown nor saved. */
  const TWO_STEPS = "password_and_second_step";
  const line = (method: string): string => {
    if (method === TWO_STEPS) return secondStepLine(stepsOf(shown("steps")));
    if (method === "passkey_only") return m.linePasskey();
    return method === "oidc_only" ? m.lineSso() : "";
  };
  const steps = $derived([
    ...SECOND_STEPS,
    ...stepsOf(base("steps")).filter((s) => !(SECOND_STEPS as readonly string[]).includes(s)),
  ]);
  /** What a way that is chosen and not yet saved asks of the organization admins. */
  const asks = $derived.by(() => {
    if (!changed.includes("methods")) return undefined;
    if (shown("methods") === "passkey_only") return m.methodPasskeyAsks();
    if (shown("methods") === "oidc_only") return m.methodSsoAsks();
    return undefined;
  });

  function type(f: SettingField, text: string) {
    edits[f] = { text, version: edits[f]?.version ?? version(f) };
    delete problems[f];
    done = "";
  }
  function choose(method: string) {
    type("methods", method);
    if (method === TWO_STEPS) return;
    delete edits.steps;
    delete problems.steps;
  }
  function setStep(step: string, on: boolean) {
    const others = stepsOf(shown("steps")).filter((s) => s !== step);
    type("steps", stepsText(on ? [...others, step] : others));
  }
  /** A setting's value in words. */
  function said(f: SettingField, value: string): string {
    if (f === "methods") return methodWord(value);
    if (f === "steps") return stepsOf(value).map(stepWord).join(", ");
    return f === "idle" ? idleWord(Number(value)) : m.days({ count: Number(value) });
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
        await tick(); // the button was disabled: focus goes to what it did
        saved?.focus();
        return;
      }
    }
    if (problems.steps) stepsOpen = true; // a field in a closed part cannot take the focus
    refusedIn = form;
  }

  // The providers and their dialogs load beside the page's own code: with them the page would weigh too much.
  const providers = () => import("#lib/signin/Providers.svelte");
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

{#snippet choice(f: "idle" | "token", label: string, help: string, options: number[], word: (n: number) => string)}
  <Field id="{id}-{f}" {label} {help} error={problems[f]}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} value={shown(f)} onchange={(e) => type(f, e.currentTarget.value)}>
          {#each options as n (n)}<option value={String(n)}>{word(n)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
{/snippet}

<div class="k-page">
  <div class="si-page">
    <PageHead title={m.title()} {back} />
    {#if settings.isPending}
      <Loading lines={5} />
    {:else if forbidden}
      <Empty heading={2} title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
    {:else if settings.isError}
      <ErrorState read error={settings.error} onRetry={() => settings.refetch()} />
    {:else}
      <form aria-label={m.formLabel()} novalidate onsubmit={submit}>
        {#if general}<div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{general}</div>{/if}
        <fieldset class="stack" disabled={save.isPending}>
          <Radios
            label={m.methods()}
            options={methods.map((value) => ({ value, label: methodWord(value), line: line(value) }))}
            bind:value={() => shown("methods"), choose}
            error={problems.methods}
          />
          {#if asks && !problems.methods}
            <div class="k-callout k-callout--warn" role="status"><Icon name="warn" />{asks}</div>
          {/if}
          {#if shown("methods") === TWO_STEPS}
            <details class="si-steps" bind:open={stepsOpen}>
              <summary>{m.steps()}<Icon name="cd" small /></summary>
              <div
                role="group"
                aria-label={m.steps()}
                aria-describedby="{id}-steps-h{problems.steps ? ` ${id}-steps-e` : ''}"
              >
                <p class="help" id="{id}-steps-h">{m.stepsHelp()}</p>
                {#each steps as step (step)}
                  <label class="k-check">
                    <input
                      type="checkbox"
                      name="{id}-steps"
                      value={step}
                      checked={stepsOf(shown("steps")).includes(step)}
                      aria-invalid={problems.steps ? "true" : undefined}
                      onchange={(e) => setStep(step, e.currentTarget.checked)}
                    />
                    {stepWord(step)}
                  </label>
                {/each}
                {#if problems.steps}<p class="k-field-msg" id="{id}-steps-e">{problems.steps}</p>{/if}
              </div>
            </details>
          {/if}
          {@render choice("idle", m.idle(), m.idleHelp(), idleChoices(base("idle")), idleWord)}
          {@render choice("token", m.token(), m.tokenHelp(), tokenChoices(base("token")), (count) => m.days({ count }))}
        </fieldset>
        {#if done}
          <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
            <Icon name="check" />{done}
          </div>
        {/if}
        <div class="actions--bar">
          <button class="k-btn k-btn--primary" disabled={save.isPending}>
            {save.isPending ? m.saving() : m.save()}
          </button>
        </div>
      </form>
      <Lazy load={providers} loading={Loading}>
        {#snippet children(Providers)}
          <Providers />
        {/snippet}
      </Lazy>
    {/if}
  </div>
</div>
