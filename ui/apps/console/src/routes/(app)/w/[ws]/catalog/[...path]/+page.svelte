<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A catalog, schema or object page, `/w/{ws}/catalog/{cat}[/{sch}[/{obj}]]`. The
     address holds names; the page reads the lookup once for the id, then the object (or the catalog or
     schema) by id. A table and a function may share a name: the first (relations come first) is
     shown, the others are links with `?kind=`. -->
<script lang="ts">
  import { afterNavigate, beforeNavigate } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { readsQuery } from "#lib/access/manages.ts";
  import { kindName, queryable } from "#lib/catalog/kindnames.ts";
  import { CERTIFIABLE, certificationsQuery } from "#lib/catalog/certification.ts";
  import { certifiesQuery } from "#lib/catalog/certifies.ts";
  import { addressName, addressParts } from "#lib/catalog/address.ts";
  import { droppedSearch, lookupQuery } from "#lib/catalog/objects.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { capabilitiesQuery } from "#lib/session.ts";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const segments = $derived(addressParts(page.url.pathname));
  const name = $derived(addressName(segments));
  // No catalog's name starts with "__", so these addresses are the workspace's branches, Recently deleted and
  // the Load data page.
  const branches = $derived(page.params.path === "__branches");
  const deleted = $derived(page.params.path === "__deleted");
  const newTable = $derived(page.params.path === "__new-table");
  const kind = $derived(page.url.searchParams.get("kind") ?? undefined);
  // An object dropped here: its name leads nowhere now, and is not looked up again while the page says so.
  let gone = $state(false);
  afterNavigate(() => (gone = false));
  const lookup = createQuery(() => ({
    ...lookupQuery(ws, name ?? "", kind),
    enabled: name !== undefined && !gone && !branches && !deleted && !newTable,
    retry: false,
  }));
  const found = $derived(lookup.data?.items[0]);
  const others = $derived(lookup.data?.items.slice(1) ?? []);

  const caps = createQuery(() => capabilitiesQuery(ws));
  const asksSql = $derived(found !== undefined && queryable(found.kind) && caps.data?.menu.includes("sql") === true);
  const reads = createQuery(() => ({
    ...readsQuery(ws, found && asksSql ? `${found.kind}/${found.id}` : ""),
    retry: false,
  }));
  // Only a clear no hides Query: when the question itself fails, the SQL page says what is wrong.
  const canQuery = $derived(asksSql && !reads.isPending && reads.data !== false);
  const catalogHome = $derived({ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: m.explorerTitle() });
  /** The steps above a schema or an object: Catalog, its catalog, its schema. */
  const crumbs = $derived([
    catalogHome,
    ...segments.slice(0, -1).map((label, i) => ({
      label,
      href: resolve("/(app)/w/[ws]/catalog/[...path]", {
        ws,
        path: segments
          .slice(0, i + 1)
          .map(encodeURIComponent)
          .join("/"),
      }),
    })),
  ]);
  const isFolder = $derived(found?.kind === "catalog" || found?.kind === "schema");

  // The object as `<kind>/<id>`, when it is of a kind that can be certified.
  const markable = $derived(found && CERTIFIABLE.includes(found.kind) ? `${found.kind}/${found.id}` : undefined);
  const certifies = createQuery(() => ({ ...certifiesQuery(ws), enabled: markable !== undefined }));
  const marks = createQuery(() => ({ ...certificationsQuery(ws), enabled: markable !== undefined }));
  let certifying = $state(false);
  /** The object the form was opened for, and how often: each opening starts from what is said of it now. */
  let certifyFor = $state.raw({ object: "", time: 0 });
  let certifySaid = $state("");
  let copied = $state(false);
  // The page stays mounted from object to object: neither the open form nor what was said belongs to the next one.
  beforeNavigate(({ to }) => {
    if (to?.url.pathname === page.url.pathname) return;
    certifying = false;
    certifySaid = "";
    copied = false;
  });
  async function copyName(text: string) {
    copied = false;
    await navigator.clipboard.writeText(text).then(
      () => (copied = true),
      () => undefined,
    );
  }

  // Loaded when first shown.
  const branchesPage = () => import("#lib/catalog/BranchesPage.svelte");
  const deletedPage = () => import("#lib/catalog/DeletedPage.svelte");
  const newTablePage = () => import("#lib/catalog/NewTablePage.svelte");
  const folderView = () => import("#lib/catalog/FolderView.svelte");
  const objectView = () => import("#lib/catalog/ObjectView.svelte");
  const certifyForm = () => import("#lib/catalog/CertifyForm.svelte");
  const certifiedBadge = () => import("#lib/catalog/CertifiedBadge.svelte");
  const readError = () => import("#lib/catalog/ReadError.svelte");
  const shareActions = () => import("#lib/share/ShareActions.svelte");
</script>

<svelte:head>
  <title
    >{branches ? m.tabBranches() : deleted ? m.deletedTitle() : newTable ? m.newTableTitle() : segments.at(-1)} · {inWorkspace(
      ws,
    )}{f.productName()}</title
  >
</svelte:head>
{#if branches}
  <Lazy load={branchesPage} loading={Loading}>
    {#snippet children(BranchesPage)}
      <BranchesPage {ws} />
    {/snippet}
  </Lazy>
{:else if deleted}
  <Lazy load={deletedPage} loading={Loading}>
    {#snippet children(DeletedPage)}
      {#key ws}<DeletedPage {ws} />{/key}
    {/snippet}
  </Lazy>
{:else if newTable}
  <Lazy load={newTablePage} loading={Loading}>
    {#snippet children(NewTablePage)}
      {#key ws}<NewTablePage {ws} />{/key}
    {/snippet}
  </Lazy>
{:else}
  <div class="k-page">
    <PageHead
      title={segments.at(-1) ?? ""}
      back={segments.length < 2 ? catalogHome : undefined}
      crumbs={segments.length < 2 ? undefined : crumbs}
    >
      {#snippet badge()}
        {#if found}
          <span class="k-badge">{kindName(found.kind)}</span>
          {#if CERTIFIABLE.includes(found.kind)}
            {@const object = `${found.kind}/${found.id}`}
            <Lazy load={certifiedBadge}>
              {#snippet children(CertifiedBadge)}<CertifiedBadge {ws} {object} />{/snippet}
            </Lazy>
          {/if}
        {/if}
      {/snippet}
      {#snippet actions()}
        {#if found}
          {@const object = `${found.kind}/${found.id}`}
          <Lazy load={shareActions}>
            {#snippet children(ShareActions)}
              {#key object}<ShareActions {ws} {object} name={found.full_name} />{/key}
            {/snippet}
          </Lazy>
          {#if canQuery}
            <!-- eslint-disable svelte/no-navigation-without-resolve -- the SQL page resolved, plus the table to start from -->
            <a
              class="k-btn k-btn--primary"
              href={`${resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" })}?from=${encodeURIComponent(name ?? "")}`}
            >
              {m.query()}
            </a>
            <!-- eslint-enable svelte/no-navigation-without-resolve -->
          {/if}
          <MoreMenu name={found.full_name}>
            {#snippet items(close)}
              <button
                role="menuitem"
                onclick={() => {
                  close();
                  void copyName(name ?? "");
                }}
              >
                {m.copyName()}
              </button>
              {#if markable && certifies.data === true && marks.data}
                <button
                  role="menuitem"
                  onclick={() => {
                    close();
                    certifySaid = "";
                    certifyFor = { object: markable, time: certifyFor.time + 1 };
                    certifying = true;
                  }}
                >
                  {m.certify()}
                </button>
              {/if}
              {#if isFolder}
                <!-- eslint-disable svelte/no-navigation-without-resolve -- Recently deleted resolved, plus its query string -->
                <a
                  role="menuitem"
                  href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" }) +
                    droppedSearch({ parent: found.id, name })}
                  onclick={close}
                >
                  {m.folderDeleted()}
                </a>
                <!-- eslint-enable svelte/no-navigation-without-resolve -->
              {/if}
            {/snippet}
          </MoreMenu>
        {/if}
      {/snippet}
    </PageHead>
    <span class="sr-only" role="status">{copied ? m.nameCopied() : certifySaid}</span>
    {#if markable && certifyFor.object === markable}
      <Lazy load={certifyForm}>
        {#snippet children(CertifyForm)}
          {#key certifyFor}
            <CertifyForm
              {ws}
              object={markable}
              current={marks.data?.find((c) => c.object === markable)}
              bind:open={certifying}
              onsaved={(said) => {
                copied = false;
                certifySaid = said;
              }}
            />
          {/key}
        {/snippet}
      </Lazy>
    {/if}
    {#if others.length > 0}
      <p>
        {m.alsoNamed()}
        {#each others as o (o.id)}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page, plus its own query string -->
          <a href={`?kind=${encodeURIComponent(o.kind)}`}>{kindName(o.kind)}</a>
        {/each}
      </p>
    {/if}
    {#if name !== undefined && lookup.isPending}
      <Loading />
    {:else if lookup.isError || !found}
      <Lazy load={readError} loading={Loading}>
        {#snippet children(ReadError)}
          <ReadError {ws} error={lookup.error} onRetry={() => lookup.refetch()} />
        {/snippet}
      </Lazy>
    {:else if found.kind === "catalog" || found.kind === "schema"}
      {@const kind = found.kind}
      <Lazy load={folderView} loading={Loading}>
        {#snippet children(FolderView)}
          {#key found.id}<FolderView {ws} {kind} id={found.id} parts={segments} />{/key}
        {/snippet}
      </Lazy>
    {:else}
      <Lazy load={objectView} loading={Loading}>
        {#snippet children(ObjectView)}
          {#key found.id}<ObjectView {ws} id={found.id} ondropped={() => (gone = true)} />{/key}
        {/snippet}
      </Lazy>
    {/if}
  </div>
{/if}
