<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The create and edit form (wireframe compute-edit.html): name, size (the admin's list),
     idle stop (30 min by default; Never says it runs until stopped), then a closed section with the engine channel
     or pin, limits and the backend (local process or Docker in phase 1), and the cost panel (cloud: credits an hour
     and the most a day). An edit keeps name, size and backend. "Who may use
     it" is the Share dialog's people list, which comes with UI-F (UI1-4); until then grants are set on Access. -->
<script lang="ts">
  import { tick, type Snippet } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { CHANNELS, fieldOfError, validate, type FieldErrors, type FormValues } from "#lib/computes/form.ts";
  import { IDLE_CHOICES, minutesText, price, sizeLine, type ComputeSize } from "#lib/computes/model.ts";
  import * as shared from "#lib/i18n/gen/compute-state.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import * as fm from "#lib/i18n/gen/computes-form.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    values = $bindable(),
    sizes,
    ws,
    editing,
    initial,
    busy,
    error,
    cancel,
    onsubmit,
  }: {
    values: FormValues;
    sizes: readonly ComputeSize[];
    ws: string;
    editing: boolean;
    /** An edit's values as it opened: a limit left as it was is not checked again (`validate`). */
    initial?: FormValues;
    busy: boolean;
    error: unknown;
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
  const general = $derived(error !== null && error !== undefined && Object.keys(server).length === 0);
  const usable = $derived(sizes.filter((s) => s.available || s.name === values.size));
  const chosen = $derived(sizes.find((s) => s.name === values.size));
  const perHour = $derived(price(chosen));

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    tried = true;
    const current = e.currentTarget as HTMLFormElement;
    if (Object.keys(validate(values, editing, initial)).length > 0) {
      await tick(); // the errors are drawn first, so the first invalid field can take focus
      current.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
      return;
    }
    answered = false;
    // Where focus was when the save went: the button, or the field Enter was pressed in.
    sentFrom = [document.activeElement, e.submitter];
    await onsubmit().catch(() => undefined);
    answered = true;
  }

  // While a save is pending the fields and the button are disabled, so focus falls to the body, or stays where the
  // save was sent from when the answer comes before they are drawn disabled (`sentFrom`). Once the answer is
  // in, a field error or an alert (a 412 the page shows above the form) takes focus, as after a check. The error
  // reaches this form a task after the save's promise ends, so this runs again when it does.
  let form = $state<HTMLFormElement>();
  let answered = $state(false);
  let sentFrom: (Element | null)[] = [];
  $effect(() => {
    if (!answered || !form || (Object.keys(errors).length === 0 && !general && !document.querySelector("[role=alert]")))
      return;
    const root = form;
    void tick().then(() => {
      const at = document.activeElement;
      if (at && at !== document.body && !sentFrom.includes(at)) {
        answered = false; // the person moved on: leave their focus, and do not move it on a later change
        return;
      }
      const target =
        root.querySelector<HTMLElement>("[aria-invalid=true]") ??
        (root.closest(".c-form")?.parentElement ?? root).querySelector<HTMLElement>("[role=alert]");
      if (!target) return;
      if (!target.matches("input, select, textarea, button")) target.tabIndex = -1;
      target.focus();
      answered = false;
    });
  });

  const idleLabel = (s: number | null) => (s === null ? fm.idleNeverOption() : minutesText(s / 60, true));
  const channelLabel = (c: string) =>
    c === "stable"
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
  const described = (field: keyof FieldErrors, help?: string) =>
    [errors[field] ? `${id}-${field}-e` : "", help ? `${id}-${field}-h` : ""].filter(Boolean).join(" ") || undefined;
</script>

<div class="c-form">
  <form class="stack" novalidate onsubmit={submit} bind:this={form}>
    {#if general}<ErrorState {error} />{/if}
    <!-- Disabled while a save is pending: a value typed then would be lost to the answer (a 412 merges the snapshot). -->
    <fieldset class="stack" disabled={busy}>
      <section class="k-panel" aria-labelledby="{id}-basics">
        <div class="k-panel-head"><h2 id="{id}-basics">{fm.basics()}</h2></div>
        <div class="k-panel-body stack">
          {#if !editing}
            <div class="k-field" class:k-field--error={errors.name}>
              <label for="{id}-name">{fm.name()}</label>
              <input
                id="{id}-name"
                class="k-input mono"
                bind:value={values.name}
                autocomplete="off"
                spellcheck="false"
                maxlength="63"
                aria-invalid={errors.name ? "true" : undefined}
                aria-describedby={described("name", "h")}
              />
              <p class="help" id="{id}-name-h">{fm.nameHelp()}</p>
              {#if errors.name}<p class="k-field-msg" id="{id}-name-e">{errors.name}</p>{/if}
            </div>
          {/if}
          <div class="k-field" class:k-field--error={errors.size}>
            <label for="{id}-size">{m.size()}</label>
            {#if usable.length === 0}
              <p class="k-field-msg">{fm.noSizes()}</p>
            {:else}
              <span class="k-select-wrap">
                <select
                  id="{id}-size"
                  class="k-select"
                  bind:value={values.size}
                  disabled={editing}
                  aria-invalid={errors.size ? "true" : undefined}
                  aria-describedby={described("size", "h")}
                >
                  {#each usable as s (s.name)}
                    {@const line = sizeLine(s.name, sizes, locale())}
                    {@const p = price(s)}
                    <option value={s.name}>
                      {p ? fm.sizeOptionPrice({ line, price: p }) : fm.sizeOption({ line })}
                    </option>
                  {/each}
                </select>
                <Icon name="cd" small />
              </span>
            {/if}
            <p class="help" id="{id}-size-h">{editing ? fm.sizeHelpEdit() : fm.sizeHelp({ ws })}</p>
            {#if errors.size}<p class="k-field-msg" id="{id}-size-e">{errors.size}</p>{/if}
          </div>
          <fieldset class="k-field">
            <legend class="k-label">{fm.idleStop()}</legend>
            <div class="c-radios">
              {#each IDLE_CHOICES as s (s)}
                <label class="k-check">
                  <input type="radio" name="{id}-idle" value={s} bind:group={values.idle} />{idleLabel(s)}
                </label>
              {/each}
            </div>
          </fieldset>
        </div>
      </section>

      <details class="k-panel c-more">
        <summary class="k-panel-head">
          <h2>{fm.more()}</h2>
          <span class="muted">{summary}</span>
        </summary>
        <div class="k-panel-body stack">
          <fieldset class="k-field">
            <legend class="k-label">{m.engineChannel()}</legend>
            <div class="c-radios">
              {#each [...CHANNELS, "pin"] as c (c)}
                <label class="k-check">
                  <input type="radio" name="{id}-ch" value={c} bind:group={values.channel} />{channelLabel(c)}
                </label>
              {/each}
            </div>
            <p class="help">{fm.engineHelp()}</p>
          </fieldset>
          {#if values.channel === "pin"}
            <div class="k-field" class:k-field--error={errors.pin}>
              <label for="{id}-pin">{fm.pinLabel()}</label>
              <input
                id="{id}-pin"
                class="k-input mono"
                bind:value={values.pin}
                autocomplete="off"
                aria-invalid={errors.pin ? "true" : undefined}
                aria-describedby={described("pin", "h")}
              />
              <p class="help" id="{id}-pin-h">{fm.pinHelp()}</p>
              {#if errors.pin}<p class="k-field-msg" id="{id}-pin-e">{errors.pin}</p>{/if}
            </div>
          {/if}
          {#each [["concurrency", fm.concurrency()], ["memoryGib", fm.memoryPerQuery()], ["timeLimitMin", fm.timeLimit()]] as const as [field, label] (field)}
            <div class="k-field" class:k-field--error={errors[field]}>
              <label for="{id}-{field}">{label}</label>
              <input
                id="{id}-{field}"
                class="k-input c-num"
                inputmode={field === "concurrency" ? "numeric" : "decimal"}
                bind:value={values[field]}
                aria-invalid={errors[field] ? "true" : undefined}
                aria-describedby={described(field, "h")}
              />
              <p class="help" id="{id}-{field}-h">{fm.limitHelp()}</p>
              {#if errors[field]}<p class="k-field-msg" id="{id}-{field}-e">{errors[field]}</p>{/if}
            </div>
          {/each}
          <fieldset class="k-field">
            <legend class="k-label">{fm.runsAs()}</legend>
            <div class="c-radios">
              {#each ["local", "docker"] as b (b)}
                <label class="k-check">
                  <input type="radio" name="{id}-be" value={b} bind:group={values.backend} disabled={editing} />
                  {b === "docker" ? m.backendDocker() : m.backendLocal()}
                </label>
              {/each}
            </div>
          </fieldset>
        </div>
      </details>
    </fieldset>

    <div class="row">
      {@render cancel()}
      <button class="k-btn k-btn--primary" disabled={busy || usable.length === 0}>
        {busy ? (editing ? fm.saving() : fm.creating()) : editing ? fm.save() : fm.create()}
      </button>
    </div>
  </form>

  <aside class="k-panel c-cost" aria-labelledby="{id}-cost">
    <div class="k-panel-head"><h2 id="{id}-cost">{fm.costTitle()}</h2></div>
    <div class="k-panel-body">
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
    </div>
  </aside>
</div>
