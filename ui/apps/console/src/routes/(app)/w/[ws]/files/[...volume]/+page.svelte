<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Files page: `/w/{ws}/files`, the volumes the person may read and their own files, and
     `/w/{ws}/files/{cat}/{sch}/{volume}`, the files of one. The address holds names, as in Tables, and the same tree
     stands at the left. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { resolve } from "$app/paths";
  import { addressParts } from "#lib/catalog/address.ts";
  import DataTree from "#lib/data/DataTree.svelte";
  import DataHead from "#lib/frame/DataHead.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/filespage.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as sh from "#lib/i18n/gen/share.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";

  const ws = $derived(page.params.ws ?? "");
  const chosen = $derived((page.params.volume ?? "") !== "");
  const parts = $derived(addressParts(page.url.pathname, "files").filter((p) => p !== ""));

  let creating = $state(false);
  /** The form is loaded the first time it is asked for, and stays. */
  let asked = $state(false);
  const volumes = () => import("#lib/files/Volumes.svelte");
  const volume = () => import("#lib/files/Volume.svelte");
  const newVolume = () => import("#lib/files/NewVolume.svelte");

  let noting = $state(false);
  let askedNote = $state(false);
  const newNotebook = () => import("#lib/notebooks/NewNotebook.svelte");
  // "+ New" opens the form here. The address then loses the parameter, so a reload does not open it again.
  $effect(() => {
    if (chosen || page.url.searchParams.get("new") !== "notebook") return;
    noting = askedNote = true;
    void goto(resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: "" }), { replace: true, reset: false });
  });
</script>

{#snippet actions()}
  <button class="k-btn k-btn--primary" type="button" onclick={() => (creating = asked = true)}>
    {m.filesNewVolume()}
  </button>
  <MoreMenu name={f.menuFiles()}>
    {#snippet items()}
      <a role="menuitem" href={resolve("/(app)/w/[ws]/files/shared-with-me", { ws })}>{sh.withMe()}</a>
      <a role="menuitem" href={resolve("/(app)/w/[ws]/files/shared-by-me", { ws })}>{sh.byMe()}</a>
    {/snippet}
  </MoreMenu>
{/snippet}

<svelte:head>
  <title>{chosen ? (parts.at(-1) ?? "") : f.menuFiles()} · {inWorkspace(ws)}{f.productName()}</title>
</svelte:head>
<DataTree {ws} at={parts} kind="volume" inFiles />
<div class="k-page">
  {#if chosen}
    <Lazy load={volume} loading={Loading}>
      {#snippet children(Volume)}{#key parts.join("\n")}<Volume {ws} {parts} />{/key}{/snippet}
    </Lazy>
  {:else}
    <DataHead {ws} current="files" {actions} bar />
    <Lazy load={volumes} loading={Loading}>
      {#snippet children(Volumes)}<Volumes {ws} />{/snippet}
    </Lazy>
  {/if}
</div>

{#if asked}
  <Lazy load={newVolume}>
    {#snippet children(NewVolume)}<NewVolume {ws} bind:open={creating} />{/snippet}
  </Lazy>
{/if}
{#if askedNote}
  <Lazy load={newNotebook}>
    {#snippet children(NewNotebook)}<NewNotebook {ws} bind:open={noting} />{/snippet}
  </Lazy>
{/if}
