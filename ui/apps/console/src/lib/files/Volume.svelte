<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One volume: its files (`?prefix=` is the open folder), and with `?tab=access` who can open it. -->
<script lang="ts">
  import { page } from "$app/state";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { addressName } from "#lib/catalog/address.ts";
  import { keepsVersions, lookupQuery, nameParts } from "#lib/catalog/objects.ts";
  import { objectQuery, ownerQuery } from "#lib/catalog/queries.ts";
  import * as files from "#lib/i18n/gen/files.ts";
  import * as m from "#lib/i18n/gen/filespage.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as shareTab from "#lib/i18n/gen/share-tab.ts";
  import { offerOf } from "#lib/requests/offer.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import { meQuery } from "#lib/session.ts";
  import ShareActions from "#lib/share/ShareActions.svelte";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab } from "#lib/ui/tabs.ts";
  import { MY_FILES } from "./places.ts";

  let { ws, parts }: { ws: string; parts: readonly string[] } = $props();

  const filesView = () => import("#lib/catalog/FilesView.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");

  /** `/files/me/files`, which the tree beside links until it knows the person's own volume. */
  const alias = $derived(parts.join(".") === MY_FILES);
  /** The volume's dotted name; undefined when the address cannot be one (a volume's name has three parts). */
  const name = $derived(alias ? MY_FILES : parts.length === 3 ? addressName([...parts]) : undefined);
  const lookup = createQuery(() => ({
    ...lookupQuery(ws, name ?? "", "volume"),
    enabled: name !== undefined,
    retry: false,
  }));
  const found = $derived(lookup.data?.items[0]);
  /** The volume itself: the lookup does not say whether it keeps versions, which a delete must know first. */
  const volume = createQuery(() => ({ ...objectQuery(ws, found?.id ?? ""), enabled: found !== undefined }));
  const mine = createQuery(() => ({ ...lookupQuery(ws, MY_FILES, "volume"), retry: false }));
  const own = $derived(found !== undefined && found.id === mine.data?.items[0]?.id);
  /** A volume the person may only ask for. */
  const offer = $derived(volume.data ? undefined : (offerOf(lookup.error) ?? offerOf(volume.error)));

  const me = createQuery(() => meQuery());
  const grants = createQuery(() => ({
    ...ownerQuery(ws, found && { kind: "volume", id: found.id }),
    retry: false,
  }));
  /** Said only when the whole list is the person themself: a list with a warning may lack somebody. */
  const alone = $derived.by(() => {
    const g = grants.data;
    const id = me.data?.id;
    return !!g && !!id && g.warnings.length === 0 && g.owner?.id === id && g.items.every((i) => i.grantee.id === id);
  });

  // The address that opens the sharing window belongs to the page of who can open the volume.
  const access = $derived(
    openTab(page.url, ["files", "access"]) === "access" || page.url.searchParams.get("share") === "1",
  );
  const here = $derived(
    resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: parts.map(encodeURIComponent).join("/") }),
  );
  const list = $derived(resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: "" }));
  const title = $derived(own || alias ? m.filesMine() : (parts.at(-1) ?? ""));
  const schema = $derived((found ? nameParts(found.full_name) : [...parts]).slice(0, -1).join("."));
  const lead = $derived(
    !found
      ? undefined
      : own && alone
        ? m.filesMineLead()
        : alone
          ? m.filesInOnlyYou({ schema })
          : m.filesIn({ schema }),
  );

  let view = $state<{ upload: (files: File[]) => void; deleted: () => void }>();
  function chosen(e: Event & { currentTarget: HTMLInputElement }) {
    const picked = [...(e.currentTarget.files ?? [])];
    e.currentTarget.value = "";
    view?.upload(picked);
  }
</script>

{#snippet actions()}
  {#if found && access}
    {#key found.id}<ShareActions {ws} object={`volume/${found.id}`} name={found.full_name} />{/key}
  {:else if found && volume.data}
    <label class="k-btn k-btn--primary up" class:off={!view}>
      {files.filesUpload()}
      <input type="file" multiple disabled={!view} onchange={chosen} />
    </label>
    <MoreMenu name={title}>
      {#snippet items(close)}
        <!-- eslint-disable svelte/no-navigation-without-resolve -- `here` is resolved above -->
        <a role="menuitem" href="{here}?tab=access">{shareTab.access()}</a>
        <!-- eslint-enable svelte/no-navigation-without-resolve -->
        <a
          role="menuitem"
          href={resolve("/(app)/w/[ws]/catalog/[...path]", {
            ws,
            path: nameParts(found.full_name).map(encodeURIComponent).join("/"),
          })}
        >
          {m.filesInCatalog()}
        </a>
        <button
          type="button"
          role="menuitem"
          onclick={() => {
            close();
            view?.deleted();
          }}
        >
          {files.filesDeletedOpen()}
        </button>
      {/snippet}
    </MoreMenu>
  {/if}
{/snippet}

<PageHead
  title={access ? shareTab.access() : title}
  back={access ? { href: here, label: title } : { href: list, label: f.menuFiles() }}
  {...lead && !access ? { lead } : {}}
  {actions}
  bar={!access && volume.data !== undefined}
/>
{#if name === undefined}
  <Empty title={m.filesNotFound()} body={m.filesNotFoundBody()} heading={2} icon="folder" />
{:else if lookup.isPending}
  <Loading />
{:else if offer}
  <Refused {ws} {offer} heading={2} />
{:else if lookup.isError || !found}
  <ErrorState read error={lookup.error} title={m.filesNotFound()} onRetry={() => lookup.refetch()} />
{:else if volume.isPending}
  <Loading />
{:else if volume.isError && !volume.data}
  <ErrorState read error={volume.error} onRetry={() => volume.refetch()} />
{:else if access}
  <Lazy load={accessTab} loading={Loading}>
    {#snippet children(AccessTab)}<AccessTab {ws} object="volume/{found.id}" name={found.full_name} />{/snippet}
  </Lazy>
{:else}
  <Lazy load={filesView} loading={Loading}>
    {#snippet children(FilesView)}
      {#key found.id}
        <FilesView
          bind:this={view}
          {ws}
          vol={found.id}
          name={title}
          fullName={found.full_name}
          versioned={keepsVersions(volume.data?.details)}
          headed
        />
      {/key}
    {/snippet}
  </Lazy>
{/if}

<style>
  .up {
    position: relative;
  }
  .up input {
    position: absolute;
    width: 1px;
    height: 1px;
    opacity: 0;
  }
  .up:focus-within {
    outline: 2px solid var(--focus);
    outline-offset: 2px;
  }
  .off {
    opacity: 0.6;
  }
</style>
