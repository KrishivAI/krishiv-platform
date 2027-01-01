<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A panel of code with its Copy button. Where the browser refuses the copy, it says to select the text. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/object.ts";
  import * as s from "#lib/i18n/gen/states.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { title, code }: { title: string; code: string } = $props();

  const id = $props.id();
  let result = $state<"copied" | "failed">();
  async function copy() {
    result = undefined;
    try {
      await navigator.clipboard.writeText(code);
      result = "copied";
      setTimeout(() => result === "copied" && (result = undefined), 2000);
    } catch {
      result = "failed";
    }
  }
</script>

<section class="k-panel" aria-labelledby={id}>
  <div class="k-panel-head">
    <h2 {id}>{title}</h2>
    <button class="k-btn k-btn--sm copy" type="button" aria-label={m.defCopy({ name: title })} onclick={copy}>
      <Icon name={result === "copied" ? "check" : "copy"} small />{s.copy()}
    </button>
  </div>
  <div class="k-panel-body">
    <span class="sr-only" role="status">{result === "copied" ? m.defCopied() : ""}</span>
    {#if result === "failed"}<p role="alert">{m.defCopyFailed()}</p>{/if}
    <pre><code>{code}</code></pre>
  </div>
</section>

<style>
  .copy {
    margin-left: auto;
  }
  pre {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  p {
    margin: 0 0 var(--space-2);
  }
</style>
