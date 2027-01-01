<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A state as a small mark with its own shape. `label` when no word stands beside it. -->
<script lang="ts">
  import Icon from "#lib/ui/Icon.svelte";
  import { markOf, type State } from "./state.ts";

  let { state, label }: { state: State; label?: string } = $props();
  const mark = $derived(markOf(state));
</script>

<span
  class={["fl-mark", `fl-mark--${mark}`]}
  role={label ? "img" : undefined}
  aria-label={label}
  aria-hidden={label ? undefined : "true"}
>
  {#if mark === "ok"}
    <Icon name="check" small />
  {:else if mark === "err"}
    <Icon name="err" small />
  {:else if mark === "warn"}
    <Icon name="warn" small />
  {:else if mark === "run"}
    <Icon name="refresh" small />
  {/if}
</span>

<style>
  .fl-mark {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: none;
    width: 16px;
    height: 16px;
    color: var(--muted);
  }
  .fl-mark--ok {
    color: var(--ok);
  }
  .fl-mark--err {
    color: var(--err);
  }
  .fl-mark--warn {
    color: var(--warn);
  }
  .fl-mark--run {
    color: var(--info);
  }
  .fl-mark--wait::before {
    content: "";
    width: 11px;
    height: 11px;
    border: 2px dotted currentColor;
    border-radius: 50%;
  }
  .fl-mark--none::before {
    content: "";
    width: 10px;
    height: 2px;
    background: currentColor;
  }
</style>
