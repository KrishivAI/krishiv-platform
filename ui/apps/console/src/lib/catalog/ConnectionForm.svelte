<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The form of a connection, drawn from its connector's manifest: a new kind of connector needs no page of its own.
     Fields of a group (`read.…`) and secrets nobody has to give wait under More options. Secrets are asked for only
     when `values` has them (a new connection), and always by name: no field takes a password. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/connectors.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormPage from "#lib/ui/FormPage.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import {
    changedKeys,
    formProblems,
    initialValues,
    isCertificates,
    isIdle,
    isMore,
    keyLabel,
    openFields,
    optionKey,
    secretKey,
    secretLabel,
    serverProblems,
  } from "./connection-values.ts";
  import {
    choiceLabel,
    fieldLabel,
    type Manifest,
    type ManifestField,
    type ManifestSecret,
    type Values,
  } from "./connectors.ts";

  const id = $props.id();
  let {
    manifest,
    values = $bindable(),
    busy,
    error,
    notice,
    action,
    cancel,
    onsubmit,
  }: {
    manifest: Manifest;
    values: Values;
    busy: boolean;
    /** The refusal of the last save: what it says about a field is shown at the field. */
    error?: unknown;
    notice?: Snippet;
    action: string;
    cancel: Snippet;
    onsubmit: () => Promise<unknown>;
  } = $props();

  let tried = $state(false);
  let sent = $state.raw<Values>({});

  const refused = $derived(serverProblems(error, sent));
  // The server's word on a field stands until that field is changed.
  const errors = $derived({
    ...Object.fromEntries(Object.entries(refused).filter(([key]) => values[key] === sent[key])),
    ...(tried ? formProblems(manifest, values) : {}),
  });

  /** Fields that belong together share a row where there is room. */
  const BESIDE: Partial<Record<string, string>> = { port: "host", user: "database", warehouse: "uri" };
  const main = $derived.by(() => {
    const rows: ManifestField[][] = [];
    for (const f of openFields(manifest).filter((f) => !isMore(f) && !isIdle(manifest, f.name, values))) {
      const last = rows.at(-1);
      if (last?.length === 1 && last[0]?.name === BESIDE[f.name]) last.push(f);
      else rows.push([f]);
    }
    return rows;
  });
  const extra = $derived(openFields(manifest).filter(isMore));
  const asked = $derived(manifest.secrets.filter((s) => values[secretKey(s.name)] !== undefined));
  const needed = $derived(asked.filter((s) => s.required));
  const optional = $derived(asked.filter((s) => !s.required));

  const moreKeys = $derived([...extra.map((f) => optionKey(f.name)), ...optional.map((s) => secretKey(s.name))]);
  const summary = $derived.by(() => {
    const changed = new Set(changedKeys(initialValues(manifest), values));
    const fields = moreKeys.filter((key) => changed.has(key)).map((key) => keyLabel(manifest.kind, key));
    return fields.length > 0 ? m.moreChanged({ fields: fields.join(", ") }) : undefined;
  });

  const HELP: Partial<Record<string, () => string>> = {
    "postgres.host": x.fieldHostHelp,
    "postgres.port": x.fieldPortHelp,
    "postgres.database": x.fieldDatabaseHelp,
    "postgres.user": x.fieldUserHelp,
    "postgres.tls_ca": m.helpTlsCa,
    "kafka.bootstrap_servers": m.helpBootstrap,
    "iceberg_rest.uri": m.helpUri,
    "iceberg_rest.warehouse": m.helpWarehouse,
    "iceberg_rest.scope": m.helpScope,
    "iceberg_rest.token_uri": m.helpTokenUri,
    "iceberg_rest.tls_ca": m.helpTlsCa,
  };
</script>

{#snippet text(key: string, label: string, help: string | undefined, short: boolean)}
  <Field id="{id}-{key}" {label} {help} error={errors[key]} {short}>
    {#snippet control(at)}
      <input
        class="k-input"
        type="text"
        inputmode={short ? "numeric" : undefined}
        autocomplete="off"
        autocapitalize="none"
        spellcheck="false"
        {...at}
        bind:value={values[key]}
      />
    {/snippet}
  </Field>
{/snippet}

{#snippet option(field: ManifestField)}
  {@const key = optionKey(field.name)}
  {@const label = fieldLabel(manifest.kind, field.name)}
  {#if field.type === "choice" && field.choices}
    <Radios
      {label}
      options={field.choices.map((choice) => ({ value: choice, label: choiceLabel(field.name, choice) }))}
      bind:value={() => values[key] ?? "", (choice) => (values[key] = choice)}
    />
  {:else if field.type === "boolean"}
    <label class="k-check">
      <input
        type="checkbox"
        checked={values[key] === "true"}
        onchange={(e) => (values[key] = String(e.currentTarget.checked))}
      />
      {label}
    </label>
  {:else if isCertificates(field)}
    <Field id="{id}-{key}" {label} help={HELP[`${manifest.kind}.${field.name}`]?.()} error={errors[key]}>
      {#snippet control(at)}
        <textarea
          class="k-textarea"
          rows="6"
          autocomplete="off"
          autocapitalize="none"
          spellcheck="false"
          {...at}
          bind:value={values[key]}></textarea>
      {/snippet}
    </Field>
  {:else}
    {@render text(key, label, HELP[`${manifest.kind}.${field.name}`]?.(), field.type === "integer")}
  {/if}
{/snippet}

{#snippet secret(slot: ManifestSecret)}
  <div class="k-form-row">
    {@render text(secretKey(slot.name), secretLabel(slot.name), x.fieldSecretHelp(), false)}
  </div>
{/snippet}

{#snippet more()}
  {#each extra as field (field.name)}
    <div class="k-form-row">{@render option(field)}</div>
  {/each}
  {#each optional as slot (slot.name)}{@render secret(slot)}{/each}
{/snippet}

<FormPage
  check={() => {
    tried = true;
    return Object.keys(formProblems(manifest, values)).length === 0;
  }}
  {errors}
  error={Object.keys(refused).length > 0 ? null : error}
  {busy}
  {notice}
  {action}
  {cancel}
  more={moreKeys.length > 0 ? more : undefined}
  moreTitle={m.more()}
  moreSummary={summary}
  onsubmit={() => {
    sent = { ...values };
    return onsubmit();
  }}
>
  <section class="k-panel" aria-labelledby="{id}-basics">
    <div class="k-panel-head"><h2 id="{id}-basics">{m.basics()}</h2></div>
    <div class="k-panel-body stack">
      <div class="k-form-row">{@render text("name", x.fieldName(), x.fieldNameHelp(), false)}</div>
      {#each main as row (row[0]?.name)}
        <div class="k-form-row">
          {#each row as field (field.name)}{@render option(field)}{/each}
        </div>
      {/each}
      {#each needed as slot (slot.name)}{@render secret(slot)}{/each}
    </div>
  </section>
</FormPage>
