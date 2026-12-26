<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The files of a pipeline by folder, those at the root first. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/pipelines-edit.ts";
  import { byFolder } from "./model.ts";

  let {
    paths,
    active,
    changed,
    onOpen,
  }: { paths: readonly string[]; active: string; changed: ReadonlySet<string>; onOpen: (path: string) => void } =
    $props();

  const folders = $derived(byFolder(paths));
</script>

{#each folders as { folder, files } (folder)}
  <h3>{folder || m.rootFolder()}</h3>
  <ul>
    {#each files as file (file.path)}
      <li>
        <button
          title={file.path}
          aria-current={file.path === active ? "true" : undefined}
          onclick={() => onOpen(file.path)}
        >
          <span class="nm">{file.name}</span>
          {#if changed.has(file.path)}<span aria-hidden="true">•</span><span class="sr-only">
              {m.fileChanged()}
            </span>{/if}
        </button>
      </li>
    {/each}
  </ul>
{/each}

<style>
  h3 {
    margin: var(--space-3) 0 var(--space-1);
    color: var(--muted);
    font: var(--t-data);
    overflow-wrap: anywhere;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  button {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    width: 100%;
    min-height: 32px;
    padding: 4px 8px;
    border: 0;
    border-radius: var(--radius-md);
    background: none;
    color: var(--text);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .nm {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  button:hover {
    background: var(--surface-2);
  }
  button[aria-current] {
    background: var(--surface-2);
    font-weight: 600;
    box-shadow: inset 2px 0 0 var(--accent);
  }
  button:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: -2px;
  }
</style>
