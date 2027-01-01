<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What to copy from a PostgreSQL source and by which publication: asked by the setup script, the setup check and the
     wizard for live changes. A publication that Krishiv makes gets its name from Krishiv, so none is asked for then.
     `children` stands after the tables. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/livechanges.ts";
  import Field from "#lib/ui/Field.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import { readTables } from "./slots.ts";
  import type { SourceAnswers } from "./source-setup.ts";

  let {
    answers = $bindable(),
    asked,
    refused,
    children,
  }: {
    answers: SourceAnswers;
    /** The form was sent once: what is missing is said from then on. */
    asked: boolean;
    /** What the server said of `tables` and `publication_name`. */
    refused: Readonly<Partial<Record<string, string>>>;
    children?: Snippet;
  } = $props();

  const problem = $derived(asked ? readTables(answers.tables).problem : undefined);
  const name = $derived(answers.publicationName);
</script>

<Field label={m.tables()} help={m.tablesHelp()} error={problem ?? refused.tables}>
  {#snippet control(at)}
    <textarea
      class="k-textarea mono"
      rows="4"
      autocapitalize="none"
      spellcheck="false"
      {...at}
      bind:value={answers.tables}></textarea>
  {/snippet}
</Field>
{@render children?.()}
<Radios
  label={m.owner()}
  options={[
    { value: "provided", label: m.ownerAdmin(), line: m.ownerAdminLine() },
    { value: "managed", label: m.ownerOurs(), line: m.ownerOursLine() },
  ]}
  bind:value={answers.publication}
/>
{#if answers.publication !== "managed"}
  <Field
    label={m.publication()}
    error={(asked && name.trim() === "" ? m.need() : undefined) ?? refused.publication_name}
  >
    {#snippet control(at)}
      <input
        class="k-input"
        autocomplete="off"
        autocapitalize="none"
        spellcheck="false"
        {...at}
        bind:value={answers.publicationName}
      />
    {/snippet}
  </Field>
  {#if name.trim() !== "" && name !== name.trim()}<p class="muted" role="status">{m.spaced()}</p>{/if}
{/if}
<Field label={m.service()}>
  {#snippet control(at)}
    <select class="k-select" {...at} bind:value={answers.service}>
      <option value="self_managed">{m.serviceSelf()}</option>
      <option value="amazon_rds">{m.serviceRds()}</option>
      <option value="other">{m.serviceOther()}</option>
    </select>
  {/snippet}
</Field>
