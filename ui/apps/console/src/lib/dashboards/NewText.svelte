<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New text": a heading and the note under it. -->
<script lang="ts">
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import type { Source, Viz } from "./document.ts";

  let {
    add,
    close,
  }: {
    /** Says why it cannot be added. */ add: (panel: { title: string; source: Source; viz: Viz }) => Promise<string>;
    close: () => void;
  } = $props();

  const uid = $props.id();
  let title = $state("");
  let text = $state("");
  let sent = $state(false);
  let refused = $state("");
  const noTitle = $derived(sent && title.trim() === "");
  const noText = $derived(sent && text.trim() === "");
</script>

<FormDialog
  open
  title={e.newText()}
  action={e.add()}
  onclose={close}
  onsubmit={async () => {
    sent = true;
    if (title.trim() && text.trim())
      refused = await add({ title: title.trim(), source: { type: "none" }, viz: { type: "text", markdown: text } });
  }}
>
  {#snippet notice()}{#if refused}<p class="k-field-msg db-wrong" role="alert">{refused}</p>{/if}{/snippet}
  <div class="k-field" class:k-field--error={noTitle}>
    <label class="k-label" for="{uid}-name">{e.nameLabel()}</label>
    <input
      class="k-input"
      id="{uid}-name"
      autocomplete="off"
      maxlength="200"
      aria-invalid={noTitle}
      bind:value={title}
    />
    {#if noTitle}<span class="k-field-msg" role="alert">{e.needName()}</span>{/if}
  </div>
  <div class="k-field" class:k-field--error={noText}>
    <label class="k-label" for="{uid}-text">{e.textLabel()}</label>
    <textarea
      class="k-textarea"
      id="{uid}-text"
      rows="5"
      aria-describedby="{uid}-help"
      aria-invalid={noText}
      bind:value={text}></textarea>
    <span class="help" id="{uid}-help">{e.textHelp()}</span>
    {#if noText}<span class="k-field-msg" role="alert">{e.needText()}</span>{/if}
  </div>
</FormDialog>
