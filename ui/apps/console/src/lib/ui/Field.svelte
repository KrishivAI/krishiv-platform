<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One field of a form: its label, its help in an (i), the control and its error.

       <Field label={m.name()} help={m.nameHelp()} error={nameError}>
         {#snippet control(at)}<input class="k-input" {...at} bind:value={name} />{/snippet}
       </Field>

     A limit goes into `help`, and the error repeats it. `hint` stays on the page: at most six words, only where a
     wrong value is likely without them. A placeholder is never the label. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import HelpTip from "./HelpTip.svelte";

  interface ControlProps {
    id: string;
    "aria-describedby": string | undefined;
    "aria-invalid": "true" | undefined;
  }

  const uid = $props.id();
  let {
    label,
    id = uid,
    help,
    docs,
    hint,
    error,
    short = false,
    control,
  }: {
    label: string;
    /** The control's id, for a page that moves the focus to it. */
    id?: string;
    help?: string | Snippet;
    docs?: string;
    hint?: string;
    error?: string;
    /** A number or a date: narrow in a `.k-form-row`. */
    short?: boolean;
    /** The input, select or textarea; it must take all the properties it is given. */
    control: Snippet<[ControlProps]>;
  } = $props();

  const about = $derived(
    [help && `${id}-help`, hint && `${id}-hint`, error && `${id}-error`].filter(Boolean).join(" ") || undefined,
  );
</script>

<div class="k-field" class:k-field--short={short} class:k-field--error={error}>
  <div class="k-label-row">
    <label for={id}>{label}</label>
    {#if help}<HelpTip topic={label} id="{id}-help" {help} {docs} />{/if}
  </div>
  {@render control({ id, "aria-describedby": about, "aria-invalid": error ? "true" : undefined })}
  {#if hint}<p class="help" id="{id}-hint">{hint}</p>{/if}
  {#if error}<p class="k-field-msg" id="{id}-error">{error}</p>{/if}
</div>
