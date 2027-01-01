<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The notebook's kept versions, newest first: when each was saved and by whom. The first is the notebook as it is
     now; any other opens read-only on the page, where it can be restored. A version written outside the platform
     names no person. -->
<script lang="ts">
  import { onMount } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import { ago } from "#lib/ago.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { listVersions, type FileVersion } from "#lib/notebooks/calls.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";

  let {
    ws,
    vol,
    path,
    open,
    onOpen,
  }: {
    ws: string;
    vol: string;
    path: string;
    /** The earlier version on the page. */
    open?: string | undefined;
    /** A version was chosen; none: the notebook as it is now. */
    onOpen: (v: FileVersion | undefined) => void;
  } = $props();

  const me = createQuery(() => meQuery());

  let versions = $state<FileVersion[]>([]);
  let next = $state<string>();
  let loading = $state(true);
  let error = $state<unknown>();
  let now = $state(Date.now());
  let readNo = 0;

  /** `more`: the next older page. `keep`: the list again, with the older pages that were opened. */
  async function load(more = false, keep = false): Promise<void> {
    const no = ++readNo;
    loading = true;
    error = undefined;
    try {
      const page = await listVersions(ws, vol, path, more ? next : undefined);
      // A later read has a newer list.
      if (no !== readNo) return;
      const last = page.versions.at(-1)?.version;
      const older = keep ? versions.findIndex((v) => v.version === last) + 1 : 0;
      if (more) versions = [...versions, ...page.versions];
      else versions = older > 0 ? [...page.versions, ...versions.slice(older)] : page.versions;
      // With older pages kept, the next page is still the one after them.
      if (older === 0 || versions.length === page.versions.length) next = page.next;
      now = Date.now();
    } catch (e) {
      if (no === readNo && !keep) error = e;
    } finally {
      if (no === readNo) loading = false;
    }
  }

  /** Reads the list again. `keep`: the notebook was saved, so what is known of older versions stands. */
  export function refresh(keep = false): void {
    if (!keep || !loading) void load(false, keep);
  }

  onMount(() => {
    void load();
    const clock = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(clock);
  });

  function writer(v: FileVersion): string {
    if (!v.written_by) return v.kind === "outside" ? m.outsideWriter() : m.unknownWriter();
    return v.written_by.id === me.data?.id ? m.versionYou() : (v.written_by.name ?? m.unknownWriter());
  }
</script>

{#if loading && versions.length === 0}
  <Loading lines={3} />
{:else if error !== undefined && versions.length === 0}
  <ErrorState read title={m.versionsFailed()} {error} onRetry={() => void load()} />
{:else}
  <ul class="k-list nb-versions">
    {#each versions as v, i (v.version)}
      <ListRow
        name={i === 0 ? m.versionCurrent() : nameText(v.committed_at, now, locale())}
        line={i === 0 ? m.versionLine({ name: writer(v), when: ago(v.committed_at, locale(), now) }) : writer(v)}
        current={open === undefined ? i === 0 : v.version === open}
        onselect={() => onOpen(i === 0 ? undefined : v)}
      />
    {/each}
  </ul>
  {#if error !== undefined}<p role="alert">{m.versionsFailed()}</p>{/if}
  {#if versions.length <= 1}
    <p class="nb-quiet">{m.versionsNone()}</p>
  {:else if next}
    <p>
      <button type="button" class="k-btn" disabled={loading} onclick={() => void load(true)}>{m.versionsMore()}</button>
    </p>
  {/if}
{/if}
