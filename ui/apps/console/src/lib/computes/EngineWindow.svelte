<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The engine of a compute and the limits of its queries. Only what the person changed is sent. When somebody else
     changed the compute meanwhile, the rest follows it, and a value that both changed is shown to the person first. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import * as m from "#lib/i18n/gen/compute-page.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import { formFrom, mergeEdit, patchBody, refusedField, validate, type EditGroup } from "./form.ts";
  import type { Compute } from "./model.ts";
  import { engineText, limitTexts } from "./page-words.ts";
  import { computeQuery } from "./queries.ts";

  let { ws, compute, onclose }: { ws: string; compute: Compute; onclose: () => void } = $props();

  const client = useQueryClient();
  const uid = $props.id();

  // The window is for this one compute, not for its name: a deleted compute's name can be taken again.
  // svelte-ignore state_referenced_locally
  const id = compute.id;
  // The compute as this window last read it: the page goes on reading it behind the window.
  // svelte-ignore state_referenced_locally
  let base = $state.raw(compute);
  // svelte-ignore state_referenced_locally
  let values = $state(formFrom(compute));
  let open = $state(true);
  let checked = $state(false);
  let replaced = $state<"before" | "changed">();
  /** What somebody else made of a value that the person changed too. */
  let theirs = $state.raw<Partial<Record<EditGroup, string>>>({});

  const wrong = $derived(checked ? validate(values, formFrom(base)) : {});

  /** Goes on from the compute as it is now. False when the person has to look again. */
  function goOnFrom(fresh: Compute): boolean {
    const merged = mergeEdit(values, base, fresh);
    const now = { engine: engineText({ ...fresh, engine_version: null }), ...limitTexts(fresh.limits, locale()) };
    values = merged.values;
    base = fresh;
    theirs = Object.fromEntries(merged.both.map((g) => [g, m.changedBoth({ value: now[g] })]));
    return merged.both.length === 0;
  }

  const save = createMutation(() => ({
    mutationFn: async () => {
      theirs = {};
      replaced = undefined;
      // Once more after a 412: a start, a stop or another size moves only the version.
      for (let again = false; ; again = true) {
        // Read first: the version alone does not tell another compute of this name apart.
        const fresh = await computeQuery(ws, base.name).queryFn();
        if (fresh.id !== id) {
          replaced = "before";
          return false;
        }
        if (!goOnFrom(fresh)) return false;
        const patch = patchBody(values, base);
        if (Object.keys(patch).length === 0) return true;
        try {
          const after = body(
            await api.PATCH("/api/v1/w/{ws}/computes/{compute}", {
              params: { path: { ws, compute: base.name }, header: ifMatch(base.generation) },
              body: patch,
            }),
          );
          if (after.id === id) return true;
          replaced = "changed";
          return false;
        } catch (e) {
          if (again || !(e instanceof ApiError && e.status === 412)) throw e;
        }
      }
    },
    onSuccess: (done: boolean) => {
      if (done) onclose();
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.computeAll(ws) }),
  }));

  const refusal = $derived(save.error instanceof ApiError ? save.error : undefined);
  const refusedVersion = $derived(
    refusal && values.channel === "pin" && refusedField(refusal) === "pin" ? refusal.body?.message : undefined,
  );

  function submit() {
    checked = true;
    if (Object.keys(wrong).length === 0) save.mutate();
  }

  const engines = $derived([
    {
      value: "stable" as const,
      label: m.stable(),
      ...(compute.engine_setting === "stable" && compute.engine_version
        ? { line: m.nowLine({ version: compute.engine_version }) }
        : {}),
    },
    { value: "lts" as const, label: m.lts() },
    { value: "preview" as const, label: m.preview(), line: m.previewLine() },
    { value: "pin" as const, label: m.oneVersion(), line: m.oneVersionLine() },
  ]);
  const problem = (error: string | undefined) => (error ? { error } : {});
</script>

{#snippet notice()}
  {#if replaced}
    <p role="alert">{replaced === "changed" ? m.replacedChanged({ name: compute.name }) : m.replaced()}</p>
  {:else if save.isError && !refusedVersion}
    <ErrorState error={save.error} title={m.saveFailed()} />
  {/if}
{/snippet}

<FormDialog
  bind:open
  title={m.engineAndLimits()}
  action={m.save()}
  busy={save.isPending}
  locked={save.isPending}
  look="window"
  onsubmit={submit}
  {onclose}
  {notice}
>
  <Radios
    label={m.engine()}
    options={engines}
    bind:value={values.channel}
    disabled={save.isPending}
    error={theirs.engine}
  />
  {#if values.channel === "pin"}
    <Field id="{uid}-pin" label={m.version()} {...problem(wrong.pin ?? refusedVersion)}>
      {#snippet control(at)}
        <input
          class="k-input"
          {...at}
          bind:value={values.pin}
          disabled={save.isPending}
          autocomplete="off"
          spellcheck="false"
        />
      {/snippet}
    </Field>
  {/if}
  <div class="k-form-row">
    <Field label={m.queriesAtOnce()} {...problem(wrong.concurrency ?? theirs.concurrency)}>
      {#snippet control(at)}
        <input
          class="k-input"
          {...at}
          bind:value={values.concurrency}
          disabled={save.isPending}
          inputmode="numeric"
          autocomplete="off"
        />
      {/snippet}
    </Field>
    <Field label={m.memoryField()} {...problem(wrong.memoryGib ?? theirs.memoryGib)}>
      {#snippet control(at)}
        <input
          class="k-input"
          {...at}
          bind:value={values.memoryGib}
          disabled={save.isPending}
          inputmode="decimal"
          autocomplete="off"
        />
      {/snippet}
    </Field>
  </div>
  <Field label={m.timeField()} {...problem(wrong.timeLimitMin ?? theirs.timeLimitMin)}>
    {#snippet control(at)}
      <input
        class="k-input"
        {...at}
        bind:value={values.timeLimitMin}
        disabled={save.isPending}
        inputmode="decimal"
        autocomplete="off"
      />
    {/snippet}
  </Field>
  <p class="muted">{m.windowNote()}</p>
</FormDialog>
