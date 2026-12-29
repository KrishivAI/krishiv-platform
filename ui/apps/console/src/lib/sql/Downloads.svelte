<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!--
  @component
  The downloads of a finished statement's whole result: the CSV or Parquet menu, or with `all` the "download all" link
  of a truncated result, or with `note` how long they are kept. Loaded once there is a result to download.
-->
<script lang="ts">
  import Dropdown from "#lib/frame/Dropdown.svelte";
  import * as m from "#lib/i18n/gen/downloads.ts";
  import Icon from "#lib/ui/Icon.svelte";

  import { DOWNLOAD_FORMATS, downloadHref, downloadName } from "./downloads.ts";

  let {
    workspace,
    statement = "",
    file,
    all = false,
    note = false,
  }: { workspace?: string; statement?: string; file?: string; all?: boolean; note?: boolean } = $props();
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- an API download (same-origin cookie, BP4), not a console route -->
{#if note}
  <p class="sqlx-note">{m.downloadKept()}</p>
{:else if all}
  <a href={downloadHref(workspace, statement, "csv")} download={downloadName(file, "csv")}>{m.downloadAll()}</a>
  {m.downloadAllRefused()}
{:else}
  <Dropdown label={m.download()} buttonClass="k-btn k-btn--sm k-btn--ghost">
    {#snippet button()}<Icon name="down" small /><span>{m.download()}</span>{/snippet}
    {#snippet items(close)}
      {#each DOWNLOAD_FORMATS as f (f)}
        <a
          role="menuitem"
          href={downloadHref(workspace, statement, f)}
          download={downloadName(file, f)}
          onclick={close}
        >
          {f === "csv" ? m.downloadCsv() : m.downloadParquet()}
        </a>
      {/each}
    {/snippet}
  </Dropdown>
{/if}
