<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A registered database, `/w/{ws}/catalog/__database/{catalog}[/{schema}[/{table}]]`: its
     schemas, a schema's tables and a table's columns, listed live by the database and filtered by the caller's grants.
     Nothing here is a copy, so there is no comment, history or Recently deleted. `?copy` on a schema is "Copy tables",
     which makes a job that copies its tables on a schedule. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { addressName, addressParts } from "#lib/catalog/address.ts";
  import { catalogQuery, lookupQuery } from "#lib/catalog/objects.ts";
  import { FOREIGN_COPY_SERVED, FOREIGN_QUERY_SERVED } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as c from "#lib/i18n/gen/catalog.ts";
  import * as copy from "#lib/i18n/gen/copytables.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as share from "#lib/i18n/gen/share-tab.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { loadPart } from "#lib/nav.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  // Asked for with the page, not after its first answer.
  const view = () => import("#lib/catalog/ForeignView.svelte");
  void loadPart(view).catch(() => undefined);
  const copyView = () => import("#lib/catalog/CopyTables.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");

  const ws = $derived(page.params.ws ?? "");
  const parts = $derived(addressParts(page.url.pathname).slice(1));
  const known = $derived(addressName(parts) !== undefined);
  // Only the catalog has an id here: its schemas and tables are the database's, read by name.
  const lookup = createQuery(() => ({
    ...lookupQuery(ws, addressName(parts.slice(0, 1)) ?? "", "catalog"),
    enabled: known,
    retry: false,
  }));
  const found = $derived(lookup.data?.items[0]);
  // No visible catalog of that name is the lookup's 404: a retry cannot change it.
  const missing = $derived(lookup.error instanceof ApiError && lookup.error.status === 404);

  // The lookup calls every catalog a catalog; its own record, which the view below reads too, says it is a database's.
  const catalog = createQuery(() => ({ ...catalogQuery(ws, found?.id ?? ""), enabled: found !== undefined }));
  const external = $derived(catalog.data?.kind === "foreign");
  // Access is given here on the database as a whole. A grant on one schema or table goes by its name, through the API.
  const whole = $derived(external && parts.length === 1);
  const tab = $derived(whole ? openTab(page.url, ["overview", "access"]) : "overview");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canQuery = $derived(
    FOREIGN_QUERY_SERVED && external && parts.length === 3 && caps.data?.menu.includes("sql") === true,
  );
  const queryHref = $derived(
    `${resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" })}?from=${encodeURIComponent(addressName(parts) ?? "")}`,
  );
  const canCopy = $derived(
    FOREIGN_COPY_SERVED && external && parts.length === 2 && caps.data?.create.includes("job") === true,
  );
  const copying = $derived(canCopy && page.url.searchParams.has("copy"));
  const here = $derived(
    resolve("/(app)/w/[ws]/catalog/__database/[...path]", { ws, path: parts.map(encodeURIComponent).join("/") }),
  );
  const title = $derived(copying ? copy.title() : (parts.at(-1) ?? ""));
  const home = $derived({ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: c.explorerTitle() });
  /** The steps above a schema or a table: Catalog, the database, its schema. */
  const crumbs = $derived([
    home,
    ...parts.slice(0, -1).map((label, i) => ({
      label,
      href: resolve("/(app)/w/[ws]/catalog/__database/[...path]", {
        ws,
        path: parts
          .slice(0, i + 1)
          .map(encodeURIComponent)
          .join("/"),
      }),
    })),
  ]);
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{f.productName()}</title></svelte:head>
<div class="k-page">
  {#snippet kind()}<span class="k-badge">{m.external()}</span>{/snippet}
  {#snippet query()}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, plus its query string -->
    <a class="k-btn k-btn--primary" href={queryHref}>{c.query()}</a>
  {/snippet}
  {#snippet copyTables()}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, plus its query string -->
    <a class="k-btn k-btn--primary" href="{here}?copy">{copy.title()}</a>
  {/snippet}
  <PageHead
    {title}
    back={copying ? { href: here, label: parts.at(-1) ?? "" } : parts.length > 1 ? undefined : home}
    crumbs={!copying && parts.length > 1 ? crumbs : undefined}
    badge={external && !copying ? kind : undefined}
    actions={canQuery ? query : canCopy && !copying ? copyTables : undefined}
  />
  {#if !known || missing || (lookup.isSuccess && !found)}
    <Empty title={m.dbNothing()} body={m.dbNothingBody()} icon="db" />
  {:else if lookup.isPending}
    <Loading />
  {:else if lookup.isError || !found}
    <ErrorState read error={lookup.error} onRetry={() => lookup.refetch()} />
  {:else}
    {#if whole}
      <Tabs
        tabs={[
          { id: "overview", label: share.overview() },
          { id: "access", label: share.access() },
        ]}
        current={tab}
        label={share.tabsLabel()}
      />
    {/if}
    {#if tab === "access"}
      <Lazy load={accessTab} loading={Loading}>
        {#snippet children(AccessTab)}
          <AccessTab {ws} object="foreign_catalog/{found.id}" name={found.full_name} />
        {/snippet}
      </Lazy>
    {:else if copying}
      {#key page.url.pathname}<Lazy load={copyView} loading={Loading}>
          {#snippet children(CopyTables)}<CopyTables {ws} cat={found.id} {parts} />{/snippet}
        </Lazy>{/key}
    {:else}
      {#key found.id}<Lazy load={view} loading={Loading}>
          {#snippet children(ForeignView)}<ForeignView {ws} cat={found.id} {parts} />{/snippet}
        </Lazy>{/key}
    {/if}
  {/if}
</div>
