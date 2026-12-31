<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One choice of a few short ones, all in sight, with the group's help in an (i) as on a Field:

       <Radios label={m.runsAs()} options={[{ value: "local", label: m.local() }, …]} bind:value={runsAs} /> -->
<script lang="ts" generics="T extends string | number | null">
  import HelpTip from "./HelpTip.svelte";

  const id = $props.id();
  let {
    label,
    help,
    options,
    value = $bindable(),
    disabled = false,
  }: {
    label: string;
    help?: string;
    /** With a `line` under each, the choices stand below one another. */
    options: readonly { value: T; label: string; line?: string }[];
    value: T;
    disabled?: boolean;
  } = $props();
  const lines = $derived(options.some((o) => o.line));
</script>

<div class="k-field" role="radiogroup" aria-labelledby="{id}-label" aria-describedby={help ? `${id}-help` : undefined}>
  <div class="k-label-row">
    <span class="k-label" id="{id}-label">{label}</span>
    {#if help}<HelpTip topic={label} id="{id}-help" {help} />{/if}
  </div>
  <div class={["k-radios", lines && "k-radios--lines"]}>
    {#each options as option (option.value)}
      <label class="k-check">
        <input type="radio" name={id} value={option.value} bind:group={value} {disabled} />{#if lines}<span>
            <b>{option.label}</b>{#if option.line}<span class="line">{option.line}</span>{/if}
          </span>{:else}{option.label}{/if}
      </label>
    {/each}
  </div>
</div>
