<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Covers a page that may hold one person's secrets while it is not known that they are still the one signed in: from
     the moment the tab is left, or another tab tells of a sign-in or a sign-out, until the server, asked after that,
     names the same person. `SignedIn.svelte` has it. What was typed stays under the cover, which nobody can see, use or
     reach by keyboard, and so does a window that opens meanwhile, as one with a one-use link does when its answer comes
     late. For another person the page is loaded anew; without an answer the cover stays and offers to ask again. For one
     who may not see the page any more, it stays until the page is gone. -->
<script module lang="ts">
  /** Counts the questions: an answer to an earlier one says nothing about now, and no two share a read. */
  let asked = 0;
</script>

<script lang="ts">
  import { useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { frameKeys, readMe } from "#lib/frame-query.ts";
  import * as m from "#lib/i18n/gen/states.ts";
  import { onOtherTab, personIs } from "#lib/person.ts";
  import { pageCovered, reloadForOther } from "#lib/session-over.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let {
    id,
  }: {
    /** Whose page it is; `undefined` while the server has not said it. */
    id: string | undefined;
  } = $props();

  const client = useQueryClient();
  let box: HTMLDialogElement;
  let covered = $state(false);
  let error = $state<unknown>();
  /** Whose page it was when it was covered. Nobody knows: then it is loaded anew for whoever is there. */
  let whose: string | undefined;
  /** What had the focus in a window that opened under the cover. */
  let under: Element | null = null;

  function cover() {
    asked++;
    error = undefined;
    if (!covered) whose = id;
    covered = true;
    pageCovered(true);
    if (box.open) return;
    under = null;
    box.showModal();
  }
  async function ask() {
    cover();
    const mine = asked;
    try {
      const queryKey = [...frameKeys.me(), "now", mine];
      const now = await client.fetchQuery({ queryKey, queryFn: readMe, staleTime: 0, gcTime: 0 });
      if (mine !== asked) return;
      if (now.id !== whose) {
        personIs(now); // drops what was typed here
        return reloadForOther();
      }
      // What the whole console goes by: the person may have another role by now.
      await client.cancelQueries({ queryKey: frameKeys.me(), exact: true });
      if (mine !== asked) return;
      client.setQueryData(frameKeys.me(), now);
      // The pages hear it in a task of its own, and those the person may not see any more go in the next render.
      await new Promise((heard) => setTimeout(heard));
      await tick();
      if (mine === asked && document.visibilityState === "visible") {
        covered = false;
        pageCovered(false);
        box.close(); // the focus goes back to where it was
        if (under instanceof HTMLElement) under.focus();
        under = null;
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
    // A window opened later lies over the earlier ones: the cover goes on top again before anything is drawn.
    const windows = new MutationObserver((changes) => {
      const opened = ({ target }: MutationRecord) =>
        target instanceof HTMLDialogElement && target !== box && target.open;
      if (!covered || !changes.some(opened)) return;
      under = document.activeElement;
      box.close();
      box.showModal();
    });
    windows.observe(document, { subtree: true, attributeFilter: ["open"] });
    return () => {
      asked++;
      pageCovered(false);
      windows.disconnect();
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
  onclose={() => covered && !box.open && box.showModal()}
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
