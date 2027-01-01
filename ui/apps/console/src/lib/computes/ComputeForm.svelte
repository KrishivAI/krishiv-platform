<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The create and edit form (wireframe compute-edit.html): name, size (the admin's list),
     idle stop (30 min by default; Never says it runs until stopped), then a closed section with the engine channel
     or pin, limits and the backend (local process or Docker in phase 1), and the cost panel (cloud: credits an hour
     and the most a day). An edit keeps name, size and backend. "Who may use
     it" is the Share dialog's people list, which comes with UI-F (UI1-4); until then grants are set on Access. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { CHANNELS, fieldOfError, validate, type FieldErrors, type FormValues } from "#lib/computes/form.ts";
  import { IDLE_CHOICES, minutesText, price, sizeLine, type ComputeSize } from "#lib/computes/model.ts";
  import * as shared from "#lib/i18n/gen/compute-state.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import * as fm from "#lib/i18n/gen/computes-form.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormPage from "#lib/ui/FormPage.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";

  let {
    values = $bindable(),
    sizes,
    editing,
    initial,
    busy,
    error,
    notice,
    cancel,
    onsubmit,
  }: {
    values: FormValues;
    sizes: readonly ComputeSize[];
    editing: boolean;
    /** An edit's values as it opened: a limit left as it was is not checked again (`validate`). */
    initial?: FormValues;
    busy: boolean;
    error: unknown;
    /** What changed while the form was open, as an alert above the fields. */
    notice?: Snippet;
    /** The Cancel link, the page's (it resolves its own route). */
    cancel: Snippet;
    /** The page's save: its promise ends with the answer (a refusal is the page's to show). */
    onsubmit: () => Promise<unknown>;
  } = $props();

  const id = $props.id();
  let tried = $state(false);
  const checked = $derived(validate(values, editing, initial));
  const server = $derived.by((): FieldErrors => {
    if (!(error instanceof ApiError)) return {};
    const field = fieldOfError(error.code);
    if (!field) return {};
    if (error.code === "KRISHIV_COMPUTE_NAME_TAKEN") return { name: fm.nameTaken() };
    if (error.code === "KRISHIV_COMPUTE_NAME_RESERVED") return { name: fm.nameReserved() };
    return { [field]: error.message };
  });
  const errors = $derived<FieldErrors>({ ...(tried ? checked : {}), ...server });
  const usable = $derived(sizes.filter((s) => s.available || s.name === values.size));
  const chosen = $derived(sizes.find((s) => s.name === values.size));
  const perHour = $derived(price(chosen));

  const idleLabel = (s: number | null) => (s === null ? fm.idleNeverOption() : minutesText(s / 60, true));
  const channelLabel = (c: string) =>
    c === "default"
      ? fm.channelDefault()
      : c === "stable"
        ? fm.channelStable()
        : c === "lts"
          ? fm.channelLts()
          : c === "preview"
            ? fm.channelPreview()
            : fm.channelPin();
  const summary = $derived(
    fm.moreSummary({
      engine: values.channel === "pin" ? values.pin || fm.channelPin() : channelLabel(values.channel),
      concurrency:
        values.concurrency.trim() === ""
          ? fm.concurrencyDefault()
          : fm.concurrencySummary({ count: Number(values.concurrency) }),
      backend: values.backend === "docker" ? fm.backendDockerShort() : fm.backendLocalShort(),
    }),
  );
</script>

<FormPage
  check={() => {
    tried = true;
    return Object.keys(checked).length === 0;
  }}
  {errors}
  error={Object.keys(server).length === 0 ? error : null}
  {notice}
  {busy}
  disabled={usable.length === 0}
  action={busy ? (editing ? fm.saving() : fm.creating()) : editing ? fm.save() : fm.create()}
  moreTitle={fm.more()}
  moreSummary={summary}
  asideTitle={fm.costTitle()}
  {cancel}
  {onsubmit}
>
  <section class="k-panel" aria-labelledby="{id}-basics">
    <div class="k-panel-head"><h2 id="{id}-basics">{fm.basics()}</h2></div>
    <div class="k-panel-body stack">
      {#if !editing}
        <Field label={fm.name()} help={fm.nameHelp()} error={errors.name}>
          {#snippet control(at)}
            <input
              class="k-input mono"
              {...at}
              bind:value={values.name}
              autocomplete="off"
              spellcheck="false"
              maxlength="63"
            />
          {/snippet}
        </Field>
      {/if}
      <Field
        label={m.size()}
        help={editing ? fm.sizeHelpEdit() : fm.sizeHelp()}
        error={usable.length === 0 ? fm.noSizes() : errors.size}
      >
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:value={values.size} disabled={editing || usable.length === 0}>
              {#each usable as s (s.name)}
                {@const line = sizeLine(s.name, sizes, locale())}
                {@const p = price(s)}
                <option value={s.name}>{p ? fm.sizeOptionPrice({ line, price: p }) : fm.sizeOption({ line })}</option>
              {/each}
            </select><Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
      <Radios
        label={fm.idleStop()}
        options={IDLE_CHOICES.map((s) => ({ value: s, label: idleLabel(s) }))}
        bind:value={values.idle}
      />
    </div>
  </section>

  {#snippet more()}
    <Radios
      label={m.engineChannel()}
      help={fm.engineHelp()}
      options={[...(editing ? [] : ["default" as const]), ...CHANNELS, "pin" as const].map((c) => ({
        value: c,
        label: channelLabel(c),
      }))}
      bind:value={values.channel}
    />
    {#if values.channel === "pin"}
      <Field label={fm.pinLabel()} help={fm.pinHelp()} error={errors.pin}>
        {#snippet control(at)}
          <input class="k-input mono" {...at} bind:value={values.pin} autocomplete="off" />
        {/snippet}
      </Field>
    {/if}
    {#each [["concurrency", fm.concurrency()], ["memoryGib", fm.memoryPerQuery()], ["timeLimitMin", fm.timeLimit()]] as const as [field, label] (field)}
      <Field {label} help={fm.limitHelp()} error={errors[field]}>
        {#snippet control(at)}
          <input
            class="k-input c-num"
            {...at}
            inputmode={field === "concurrency" ? "numeric" : "decimal"}
            bind:value={values[field]}
          />
        {/snippet}
      </Field>
    {/each}
    <Radios
      label={fm.runsAs()}
      options={[
        { value: "local", label: m.backendLocal() },
        { value: "docker", label: m.backendDocker() },
      ]}
      bind:value={values.backend}
      disabled={editing}
    />
  {/snippet}

  {#snippet aside()}
    {#if perHour && chosen?.credits_per_hour != null}
      <dl class="kv">
        <dt>{fm.costRunning()}</dt>
        <dd>{m.perHour({ price: perHour })}</dd>
        <dt>{fm.costStopped()}</dt>
        <dd>{fm.costNothing()}</dd>
        <dt>{fm.costMost()}</dt>
        <dd>{fm.costMostValue({ price: shared.credits({ count: chosen.credits_per_hour * 24 }) })}</dd>
      </dl>
    {:else}
      <p>{fm.costOpen()}</p>
    {/if}
  {/snippet}
</FormPage>
