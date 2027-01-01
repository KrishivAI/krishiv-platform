<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- While it is on the page, leaving with something typed that is not saved asks first. -->
<script lang="ts">
  import { beforeNavigate, type BeforeNavigate } from "$app/navigation";
  import { page } from "$app/state";
  import { leavesSession } from "#lib/session-over.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { changed, saved = false }: { changed: boolean; saved?: boolean } = $props();

  // A step on a phone has the same address, so it is no leaving; nor is the way on after a save. One that
  // still runs can fail, so leaving asks until it is done.
  const leave = () => import("./Leave.svelte");
  let asking = $state(false);
  let target = $state.raw<BeforeNavigate>();
  /** One move was agreed to: the page can stay for another job, and then the next one asks again. */
  let passing = false;
  beforeNavigate((move) => {
    if (passing) return void (passing = false);
    if (saved || !changed || move.to?.url.pathname === page.url.pathname || leavesSession(move.to)) return;
    move.cancel();
    if (move.willUnload || !move.to) return;
    target = move;
    asking = true;
  });
</script>

{#if target}
  {@const leaving = target}
  <Lazy load={leave} loading={Loading}>
    {#snippet children(Leave)}
      <Leave bind:open={asking} {leaving} onleave={() => (passing = true)} />
    {/snippet}
  </Lazy>
{/if}
