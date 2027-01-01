<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A catalog, schema or object page, `/w/{ws}/catalog/{cat}[/{sch}[/{obj}]]`. The
     address holds names; the page reads the lookup once for the id, then the object (or the catalog or
     schema) by id. A table and a function may share a name: the first (relations come first) is
     shown, the others are links with `?kind=`. A table or a view has two actions in its head, Query and a menu with all
     the others; on a phone Query stands at the bottom, under the thumb. -->
<script lang="ts">
  import { afterNavigate, beforeNavigate, goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { managesQuery, readsQuery } from "#lib/access/manages.ts";
  import { kindName, queryable } from "#lib/catalog/kindnames.ts";
  import { CERTIFIABLE, certificationsQuery } from "#lib/catalog/certification.ts";
  import { certifiesQuery } from "#lib/catalog/certifies.ts";
  import { addressName, addressParts } from "#lib/catalog/address.ts";
  import { droppedSearch, HAS_LINEAGE, lookupQuery, SAMPLED } from "#lib/catalog/objects.ts";
  import { LINEAGE_SERVED, LIVE_CHANGES_SERVED } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as l from "#lib/i18n/gen/lineage.ts";
  import * as b from "#lib/i18n/gen/share-button.ts";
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
  const live = $derived(LIVE_CHANGES_SERVED && page.params.path === "__live");
  const kind = $derived(page.url.searchParams.get("kind") ?? undefined);
  // An object dropped here: its name leads nowhere now, and is not looked up again while the page says so.
  let gone = $state(false);
  afterNavigate(() => (gone = false));
  const lookup = createQuery(() => ({
    ...lookupQuery(ws, name ?? "", kind),
    enabled: name !== undefined && !gone && !branches && !deleted && !newTable && !live,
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
  // An object leads back to its schema and a catalog to the list; a schema has the steps above it.
  const back = $derived(segments.length === 2 ? undefined : crumbs.at(-1));
  const plain = $derived(found !== undefined && SAMPLED.includes(found.kind));
  const manages = createQuery(() => ({
    ...managesQuery(ws, found && plain ? `${found.kind}/${found.id}` : ""),
    retry: false,
  }));
  /** What the object's page says of it in one line; its place is kept until that is known. */
  let lead = $state<string>();
  let more = $state.raw<{ label: string; href: string }[]>([]);
  let ask = $state.raw<{ what: "comment" | "rename" | "drop" }>();
  const waits = $derived(lead === undefined && segments.length > 2 && !lookup.isError && (plain || lookup.isPending));
  let shown = $state<HTMLElement>();
  const toMenu = () => shown?.querySelector<HTMLElement>(".k-page-head .actions > :last-child > button")?.focus();
  const queryHref = $derived(
    `${resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" })}?from=${encodeURIComponent(name ?? "")}`,
  );
  const isFolder = $derived(found?.kind === "catalog" || found?.kind === "schema");

  // The object as `<kind>/<id>`, when it is of a kind that can be certified.
  const markable = $derived(found && CERTIFIABLE.includes(found.kind) ? `${found.kind}/${found.id}` : undefined);
  const certifies = createQuery(() => ({ ...certifiesQuery(ws), enabled: markable !== undefined }));
  const marks = createQuery(() => ({ ...certificationsQuery(ws), enabled: markable !== undefined }));
  let certifying = $state(false);
  /** The object the form was opened for, and how often: each opening starts from what is said of it now. */
  let certifyFor = $state.raw({ object: "", time: 0 });
  let certifySaid = $state("");
  let copied = $state("");
  let nameFailed = $state(false);
  /** The page's address, shown to copy by hand when it could not be copied. */
  let linkFailed = $state("");
  // The page stays mounted from object to object: neither the open form nor what was said belongs to the next one.
  beforeNavigate(({ to }) => {
    if (to?.url.pathname === page.url.pathname) return;
    certifying = false;
    certifySaid = "";
    copied = "";
    nameFailed = false;
    linkFailed = "";
    lead = undefined;
    more = [];
    ask = undefined;
  });
  async function copyName(text: string) {
    copied = linkFailed = "";
    nameFailed = false;
    // On a server opened without https the browser has no clipboard at all, which throws here too.
    try {
      await navigator.clipboard.writeText(text);
      copied = m.nameCopied();
    } catch {
      nameFailed = true;
    }
  }
  async function copyLink() {
    copied = linkFailed = "";
    nameFailed = false;
    const at = new URL(page.url.href);
    at.searchParams.delete("share");
    const address = at.origin + at.pathname + at.search;
    try {
      await navigator.clipboard.writeText(address);
      copied = b.copied();
    } catch {
      linkFailed = address;
    }
  }
  function share() {
    const to = new URL(page.url.href);
    to.searchParams.set("share", "1");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(to.pathname + to.search, { replace: true, reset: false });
  }

  // Loaded when first shown.
  const branchesPage = () => import("#lib/catalog/BranchesPage.svelte");
  const deletedPage = () => import("#lib/catalog/DeletedPage.svelte");
  const newTablePage = () => import("#lib/catalog/NewTablePage.svelte");
  const liveWizard = () => import("#lib/catalog/LiveWizard.svelte");
  const folderView = () => import("#lib/catalog/FolderView.svelte");
  const objectView = () => import("#lib/catalog/ObjectView.svelte");
  const certifyForm = () => import("#lib/catalog/CertifyForm.svelte");
  const certifiedBadge = () => import("#lib/catalog/CertifiedBadge.svelte");
  const readError = () => import("#lib/catalog/ReadError.svelte");
  const shareActions = () => import("#lib/share/ShareActions.svelte");
</script>

<svelte:head>
  <title
    >{branches
      ? m.tabBranches()
      : deleted
        ? m.deletedTitle()
        : newTable
          ? m.newTableTitle()
          : live
            ? m.liveTitle()
            : segments.at(-1)} · {inWorkspace(ws)}{f.productName()}</title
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
{:else if live}
  <Lazy load={liveWizard} loading={Loading}>
    {#snippet children(LiveWizard)}
      {#key `${ws} ${page.url.searchParams.get("connection")}`}<LiveWizard {ws} />{/key}
    {/snippet}
  </Lazy>
{:else}
  <div class="k-page" class:o-plain={plain} bind:this={shown}>
    <PageHead title={segments.at(-1) ?? ""} {...back ? { back } : { crumbs }} lead={waits ? "…" : (lead ?? "")}>
      {#snippet badge()}
        {#if found}
          {#if !plain}<span class="k-badge">{kindName(found.kind)}</span>{/if}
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
              {#key object}
                <ShareActions {ws} {object} name={found.full_name} {...plain ? { onclosed: toMenu } : {}} />
              {/key}
            {/snippet}
          </Lazy>
          {#if canQuery}
            <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above -->
            <a class="k-btn k-btn--primary o-query" href={queryHref}>{m.query()}</a>
          {/if}
          <MoreMenu name={found.full_name}>
            {#snippet items(close)}
              {#if plain}
                {#if manages.data === true}
                  <button role="menuitem" onclick={() => (close(), share())}>{b.share()}</button>
                {/if}
                <button role="menuitem" onclick={() => (close(), void copyLink())}>{b.copyLink()}</button>
              {/if}
              <button
                role="menuitem"
                onclick={() => {
                  close();
                  void copyName(name ?? "");
                }}
              >
                {m.copyName()}
              </button>
              {#if plain}
                <button role="menuitem" onclick={() => (close(), (ask = { what: "comment" }))}>
                  {m.commentEdit()}
                </button>
              {/if}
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
              {#each more as view (view.label)}
                <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page's own tabs -->
                <a role="menuitem" href={view.href} onclick={close}>{view.label}</a>
              {/each}
              {#if plain && LINEAGE_SERVED && HAS_LINEAGE.includes(found.kind)}
                <button role="menuitem" onclick={() => (close(), (ask = { what: "rename" }))}>{l.rename()}</button>
                <button role="menuitem" class="danger" onclick={() => (close(), (ask = { what: "drop" }))}>
                  {l.drop()}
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
    <span class="sr-only" role="status">{copied || certifySaid}</span>
    {#if nameFailed}<p role="alert">{b.nameCopyFailed()}</p>{/if}
    {#if linkFailed}
      <div class="k-field o-link" role="alert">
        <label for="o-link">{b.copyFailed()}</label>
        <input id="o-link" class="k-input" readonly value={linkFailed} onfocus={(e) => e.currentTarget.select()} />
      </div>
    {/if}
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
                copied = "";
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
          {#key found.id}
            <ObjectView
              {ws}
              id={found.id}
              bind:lead
              bind:more
              {ask}
              ondropped={() => (gone = true)}
              onclosed={toMenu}
            />
          {/key}
        {/snippet}
      </Lazy>
      {#if plain && canQuery && !gone}
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above -->
        <div class="o-bar"><a class="k-btn k-btn--primary" href={queryHref}>{m.query()}</a></div>
      {/if}
    {/if}
  </div>
{/if}

<style>
  .o-link {
    max-width: var(--w-form);
    margin-bottom: var(--space-4);
  }
  .o-bar {
    display: none;
  }
  @media (max-width: 767px) {
    /* The last lines are not behind the bar. */
    .o-plain:has(.o-bar) {
      padding-bottom: 92px;
    }
    .o-plain :global(.k-page-head) {
      flex-wrap: nowrap;
    }
    .o-plain :global(.k-page-title) {
      flex: 1;
    }
    .o-plain :global(.k-page-head .actions) {
      width: auto;
    }
    .o-plain :global(.o-query) {
      display: none;
    }
    .o-bar {
      position: fixed;
      inset: auto 0 var(--bar-b);
      z-index: var(--z-sticky);
      display: grid;
      padding: var(--space-3) var(--space-4);
      border-top: 1px solid var(--border);
      background: var(--bg);
    }
  }
</style>
