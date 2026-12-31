<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The connections on the catalog's first page. Loaded once there is one to list: the names of the connectors' kinds
     and fields come with it, which a workspace without connections does not need. -->
<script lang="ts">
  import type { ComponentProps } from "svelte";
  import { resolve } from "$app/paths";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as n from "#lib/i18n/gen/connectors.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import More from "#lib/states/More.svelte";
  import { addressOf, kindName } from "./connectors.ts";
  import type { Connection } from "./external.ts";

  let {
    ws,
    items,
    list,
  }: {
    ws: string;
    items: Connection[];
    /** The query the items come from, for its next page. */
    list: ComponentProps<typeof More>["list"];
  } = $props();

  const when = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
</script>

<h2>{x.connections()}</h2>
<div class="k-grid-wrap">
  <table class="k-grid k-grid--rows" aria-label={x.connections()}>
    <thead>
      <tr>
        <th scope="col">{m.listName()}</th>
        <th scope="col">{n.columnKind()}</th>
        <th scope="col">{n.columnAddress()}</th>
        <th scope="col">{x.fieldDatabase()}</th>
        <th scope="col">{m.listCreated()}</th>
      </tr>
    </thead>
    <tbody>
      {#each items as c (c.id)}
        <tr>
          <td class="lead">
            <a href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: c.id })}>
              {c.name}
            </a>
          </td>
          <td data-label={n.columnKind()}>{kindName(c.kind)}</td>
          <td data-label={n.columnAddress()}>{addressOf(c)}</td>
          <td data-label={x.fieldDatabase()}>{c.options.database ?? "–"}</td>
          <td data-label={m.listCreated()}>{when.format(new Date(c.created_at))}</td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>
<More {list} label={m.folderMore()} />
