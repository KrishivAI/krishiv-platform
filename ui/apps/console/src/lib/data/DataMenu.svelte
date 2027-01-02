<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What else can be done in Data, in the "…" menu of its first page. Loaded beside the page. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { branchesQuery } from "#lib/catalog/branches.ts";
  import { FOREIGN_CATALOGS_SERVED } from "#lib/catalog/served.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as d from "#lib/i18n/gen/data.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import { SECRETS_SERVED } from "#lib/secrets/served.ts";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";

  let { ws, create, oncatalog }: { ws: string; create: readonly string[]; oncatalog: () => void } = $props();

  // Branches are linked once the server answers its list: one without the branch routes answers 404, and a link would
  // lead to an error page. The same entry is the one the Branches page reads first.
  const branches = createInfiniteQuery(() => ({ ...branchesQuery(ws), retry: false }));
  const branchesServed = $derived(
    branches.isSuccess || (branches.isError && !(branches.error instanceof ApiError && branches.error.status === 404)),
  );
</script>

<MoreMenu name={d.treeLabel()}>
  {#snippet items(close)}
    {#if create.includes("catalog")}
      <button
        role="menuitem"
        type="button"
        onclick={() => {
          close();
          oncatalog();
        }}
      >
        {m.newCatalog()}
      </button>
    {/if}
    {#if create.includes("connection")}
      <a role="menuitem" href={resolve("/(app)/w/[ws]/catalog/__connect", { ws })}>
        {FOREIGN_CATALOGS_SERVED ? x.connectTitle() : x.connectNew()}
      </a>
    {/if}
    {#if branchesServed}
      <a role="menuitem" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__branches" })}>
        {m.tabBranches()}
      </a>
    {/if}
    <a role="menuitem" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" })}>
      {m.deletedTitle()}
    </a>
    <a role="menuitem" href={resolve("/(app)/w/[ws]/settings/tags", { ws })}>{m.openTags()}</a>
    {#if SECRETS_SERVED}
      <a role="menuitem" href={resolve("/(app)/w/[ws]/settings/secrets", { ws })}>{m.openSecrets()}</a>
    {/if}
  {/snippet}
</MoreMenu>
