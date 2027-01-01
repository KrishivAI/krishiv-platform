<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Covers a page that may hold one person's secrets while it is not known that they are still the one signed in: from
     the moment the tab is left, or another tab tells of a sign-in or a sign-out, until the server, asked after that,
     names the same person. What was typed stays under the cover, which nobody can see, use or reach by keyboard. For
     another person the page is loaded anew; without an answer the cover stays and offers to ask again. -->
<script module lang="ts">
  /** Counts the questions: an answer to an earlier one says nothing about now, and no two share a read. */
  let asked = 0;
</script>

<script lang="ts">
  import { useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { frameKeys, readMe } from "#lib/frame-query.ts";
  import * as m from "#lib/i18n/gen/states.ts";
  import { onOtherTab } from "#lib/person.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { id }: { /** Whose page it is. */ id: string } = $props();

  const client = useQueryClient();
  let box: HTMLDialogElement;
  let covered = $state(false);
  let error = $state<unknown>();

  function cover() {
    asked++;
    error = undefined;
    covered = true;
    if (!box.open) box.showModal();
  }
  async function ask() {
    cover();
    const mine = asked;
    try {
      const queryKey = [...frameKeys.me(), "now", mine];
      const now = await client.fetchQuery({ queryKey, queryFn: readMe, staleTime: 0, gcTime: 0 });
      if (mine !== asked) return;
      if (now.id !== id) location.reload();
      else if (document.visibilityState === "visible") {
        covered = false;
        box.close(); // the focus goes back to where it was
      }
    } catch (e) {
      // After a `401` the sign-in page is on its way.
      if (mine === asked && !(e instanceof ApiError && e.status === 401)) error = e;
    }
  }

  $effect(() => {
    const turned = () => (document.visibilityState === "visible" ? void ask() : cover());
    window.addEventListener("visibilitychange", turned);
    const stop = onOtherTab(() => void ask());
    return () => {
      asked++;
      window.removeEventListener("visibilitychange", turned);
      stop();
    };
  });
</script>

<!-- A browser may close it on a second Escape whatever `cancel` says: then it is opened again. -->
<dialog
  bind:this={box}
  class="cover"
  aria-label={m.loading()}
  oncancel={(e) => e.preventDefault()}
  onclose={() => covered && box.showModal()}
>
  {#if error}
    <ErrorState {error} onRetry={() => void ask()} />
  {:else if covered}
    <Loading />
  {/if}
</dialog>

<style>
  .cover {
    position: fixed;
    inset: 0;
    width: 100vw;
    max-width: none;
    height: 100dvh;
    max-height: none;
    margin: 0;
    padding: var(--space-6) var(--space-8);
    border: 0;
    border-radius: 0;
    background: var(--bg);
    color: var(--text);
  }
</style>
