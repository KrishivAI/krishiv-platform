<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!--
  @component
  The session ended while a new query is not saved. Signing in with a password or passkey keeps its text in this tab,
  so the page goes on without a question; a provider's sign-in loads the console again and loses it.
  Loaded once that happens.
-->
<script lang="ts">
  import { onMount } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql_out.ts";
  import FormDialog from "#lib/ui/FormDialog.svelte";

  let {
    text,
    onsignin,
    onclose,
  }: {
    /** The query as it is now. */
    text: () => string;
    /** Goes to the sign-in page. `told`: the person saw that the text may be lost. */
    onsignin: (told: boolean) => void;
    onclose: () => void;
  } = $props();

  let open = $state(true);
  let loses = $state<"yes" | "maybe">();
  let copied = $state<boolean>();
  let why: HTMLElement | undefined = $state();

  // Copying is what there is to do; the window has no field to start in, and would start at its close button.
  $effect(() => why?.closest("form")?.querySelector<HTMLElement>("footer .k-btn--primary")?.focus());

  onMount(() => {
    let gone = false;
    void (async () => {
      try {
        const ways = body(await api.GET("/api/v1/auth/methods"));
        if (gone) return;
        if (!ways.oidc.length) onsignin(false);
        else loses = ways.password || ways.passkey ? "maybe" : "yes";
      } catch {
        loses = "maybe";
      }
    })();
    return () => (gone = true);
  });

  async function copy() {
    copied = undefined;
    try {
      await navigator.clipboard.writeText(text());
      copied = true;
    } catch {
      copied = false;
    }
  }
</script>

{#if loses}
  <FormDialog bind:open look="small" title={m.title()} action={m.copy()} onsubmit={() => void copy()} {onclose}>
    {#snippet other()}
      <button type="button" class="k-btn" onclick={() => onsignin(true)}>{m.signIn()}</button>
    {/snippet}
    <p bind:this={why}>{loses === "yes" ? m.lost() : m.maybeLost()}</p>
    <p role="status">{copied === undefined ? "" : copied ? m.copied() : m.copyFailed()}</p>
  </FormDialog>
{/if}
