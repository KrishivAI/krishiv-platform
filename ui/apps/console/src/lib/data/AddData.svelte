<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Add data, `/w/{ws}/catalog/__new-table` (the catch-all catalog route shows it and sets its title: a route of its
     own adds to every page's first JavaScript).
     Choose a file, then say where it is kept and where its rows go, then check its columns, then the load and its end.
     A file of this computer is uploaded when its columns are checked. The file is kept in the address
     (`?volume=&path=`), so a reload loses only the choices. The check is a preview load of the first 1,000 rows on the
     person's compute. The load names the file's version that was checked and goes with an Idempotency-Key. The server
     writes the SQL. -->
<script lang="ts">
  import "./add.css";
  import { onDestroy, tick } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { addressName, addressOf } from "#lib/catalog/address.ts";
  import {
    currentVersion,
    ended,
    FILE_CHANGED,
    loadQuery,
    outcomeUnknown,
    previewGone,
    previewQuery,
    startLoad,
    type LoadRequest,
  } from "#lib/catalog/loads.ts";
  import {
    badValues,
    insideVolume,
    loadableName,
    loadColumns,
    loadFormat,
    loadType,
    optionsFor,
    PREVIEW_ROWS,
    suggestType,
    tableNameFor,
    type ColumnPlan,
    type ReadOptions,
    type WriteMode,
  } from "#lib/catalog/newtable.ts";
  import { lookupQuery, nameParts } from "#lib/catalog/objects.ts";
  import { kindName } from "#lib/catalog/connectors.ts";
  import { FOREIGN_CATALOGS_SERVED } from "#lib/catalog/served.ts";
  import { cellText } from "#lib/sql/cells.ts";
  import { storedChoice } from "#lib/computes/current.svelte.ts";
  import { runsSql, toChoose } from "#lib/computes/only.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import NewVolume from "#lib/files/NewVolume.svelte";
  import { MY_FILES, placesOf, placesQuery, roomsQuery, tablesQuery } from "#lib/files/places.ts";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/add-data.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import CheckColumns from "./CheckColumns.svelte";
  import ChoiceRows from "./ChoiceRows.svelte";

  const client = useQueryClient();
  const phone = new MediaQuery("(max-width: 767px)", false);
  let { ws }: { ws: string } = $props();

  let root: HTMLElement | undefined = $state();
  /** A pressed button that the page takes away would drop the keyboard's place: it goes to the page's title instead. A
      focus the person has put elsewhere stays. */
  async function keepFocus() {
    await tick();
    if (document.activeElement !== null && document.activeElement !== document.body) return;
    const title = root?.querySelector("h1");
    if (!title) return;
    title.tabIndex = -1;
    title.focus();
  }

  // The file: one of this computer until it is uploaded, then one in a volume, which the address names.
  const asked = { volume: page.url.searchParams.get("volume") ?? "", path: page.url.searchParams.get("path") ?? "" };
  /** Where the table goes, when the page was opened from a schema. */
  const into = nameParts(page.url.searchParams.get("into") ?? "");
  const opensFile = asked.volume !== "" && asked.path !== "";
  let step = $state<"start" | "file" | "check">(opensFile ? "file" : "start");
  let local = $state.raw<File>();
  let volume = $state(opensFile ? asked.volume : "");
  let path = $state(opensFile ? asked.path : "");
  /** The volume's id, which a load names. */
  let volId: string | undefined;
  let fileError = $state<string>();
  /** The kind of source asked for, which the address names (`?from=`). Only what a database can be used for is offered:
      reading it in place. Nothing reads a Kafka connection yet. */
  const SOURCES: readonly string[] = FOREIGN_CATALOGS_SERVED ? ["postgres"] : [];
  const source = $derived(SOURCES.find((kind) => kind === page.url.searchParams.get("from")));
  const connections = () => import("./SourceConnections.svelte");
  let sending = $state<number>();
  let upload: AbortController | undefined;
  /** Its bytes are all there and the volume makes the file of them: too late to stop. */
  let storing = $state(false);
  // The page is left: what still runs must not go on to another page's address.
  onDestroy(() => {
    turn++;
    upload?.abort();
  });
  const fileName = $derived(local?.name ?? path.split("/").at(-1) ?? path);

  /** Grows when the person goes for another file: what still runs for the one before changes nothing more, not even
      the error shown. */
  let turn = 0;
  async function checkAsked(): Promise<boolean> {
    if (insideVolume(asked.path)) {
      try {
        const found = (await client.fetchQuery(lookupQuery(ws, asked.volume, "volume"))).items[0];
        if (turn > 0) return false;
        if (found?.kind === "volume") {
          volId = found.id;
          return true;
        }
        fileError = m.notVolume({ name: asked.volume });
      } catch (e) {
        if (turn > 0) return false;
        fileError = e instanceof ApiError && e.status !== 404 ? e.message : m.notVolume({ name: asked.volume });
      }
    } else fileError = m.notInside();
    forget();
    return false;
  }

  /** Keeps the file in the address, so a reload or a shared link opens on it. */
  function remember() {
    const url = new URL(page.url.href);
    for (const [key, value] of [
      ["volume", volume],
      ["path", path],
    ] as const) {
      if (value === "") url.searchParams.delete(key);
      else url.searchParams.set(key, value);
    }
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, shallow: true });
  }

  /** Back to the start, with nothing kept of this file: the next one gets a table of its own. */
  function forget() {
    turn++;
    upload?.abort();
    sending = undefined;
    storing = false;
    local = undefined;
    volume = "";
    path = "";
    volId = undefined;
    step = "start";
    starting = false;
    version = undefined;
    readAs = undefined;
    readId = undefined;
    runError = undefined;
    noVersion = false;
    changed = false;
    plans = [];
    writeId = undefined;
    writeError = undefined;
    writing = false;
    // Starting over is the person's own choice to load again, also after a load whose outcome is unknown.
    writeKey = undefined;
    unanswered = false;
    mode = "create";
    table = "";
    name = "";
    tried = false;
    void keepFocus();
  }
  function another() {
    fileError = undefined;
    const kept = path !== "";
    forget();
    if (kept) remember();
  }

  let fileInput: HTMLInputElement | undefined = $state();
  async function picked(e: Event & { currentTarget: HTMLInputElement }) {
    const file = e.currentTarget.files?.[0];
    e.currentTarget.value = "";
    if (!file) return;
    fileError = undefined;
    if (!loadableName(file.name)) {
      fileError = m.notAFile({ name: file.name });
      return;
    }
    const mine = ++turn;
    // The upload code is the Files page's, loaded only when a file is chosen (the page's size budget).
    const { MAX_FILE_BYTES } = await import("#lib/catalog/files.ts");
    if (mine !== turn) return;
    if (file.size > MAX_FILE_BYTES) {
      fileError = m.tooLarge();
      return;
    }
    local = file;
    options = optionsFor(file.name);
    name = tableNameFor(file.name);
    step = "file";
    void keepFocus();
  }

  // Where a file of this computer is kept.
  const mine = createQuery(() => ({
    ...lookupQuery(ws, MY_FILES, "volume"),
    enabled: local !== undefined,
    retry: false,
  }));
  const given = createQuery(() => ({
    ...lookupQuery(ws, asked.volume, "volume"),
    enabled: local !== undefined && asked.volume !== "",
    retry: false,
  }));
  const placeList = createInfiniteQuery(() => ({ ...placesQuery(ws), enabled: local !== undefined }));
  let made = $state.raw<{ id: string; full_name: string }>();
  let place = $state("");
  let naming = $state(false);
  const places = $derived.by(() => {
    const list = placesOf(placeList.data?.pages ?? [], mine.data?.items[0]);
    // A volume made here, or named by the address, can be past the pages read.
    for (const v of [given.data?.items[0], made])
      if (v && !list.some((p) => p.id === v.id)) list.push({ id: v.id, full_name: v.full_name, mine: false });
    return list;
  });
  const keep = $derived(
    places.find((p) => p.id === place) ??
      places.find((p) => p.id === given.data?.items[0]?.id) ??
      places.find((p) => p.mine) ??
      (places.length === 1 && !placeList.hasNextPage ? places[0] : undefined),
  );

  // Where its rows go.
  let mode = $state<WriteMode>("create");
  let room = $state("");
  let name = $state(opensFile ? tableNameFor(asked.path) : "");
  let table = $state("");
  const roomList = createInfiniteQuery(() => ({ ...roomsQuery(ws), enabled: step === "file" && mode === "create" }));
  const tableList = createInfiniteQuery(() => ({ ...tablesQuery(ws), enabled: step === "file" && mode === "append" }));
  /** A schema as the lists here name it: its catalog's and its own name. */
  const roomOf = (parts: readonly string[]) =>
    parts[0] !== undefined && parts[1] !== undefined ? JSON.stringify([parts[0], parts[1]]) : "";
  const partsOf = (key: string): string[] => (key === "" ? [] : (JSON.parse(key) as string[]));
  const near = $derived(roomOf(into.length > 1 ? into : nameParts(volume || (keep?.full_name ?? ""))));
  const rooms = $derived.by(() => {
    const read = (roomList.data?.pages ?? []).flatMap((p) => p.rooms);
    const list = read
      .toSorted((a, b) => Number(a.personal) - Number(b.personal) || a.name.localeCompare(b.name))
      .map((r) => roomOf([r.catalog, r.schema]));
    // The one proposed, or chosen, can be past the pages read.
    for (const r of [near, room]) if (r !== "" && !list.includes(r)) list.unshift(r);
    return list;
  });
  const schema = $derived(room || near || (rooms.length === 1 && !roomList.hasNextPage ? (rooms[0] ?? "") : ""));
  const tables = $derived(
    [...new Set((tableList.data?.pages ?? []).flatMap((p) => p.tables))].toSorted((a, b) => a.localeCompare(b)),
  );
  const target = $derived.by((): readonly [string, string, string] | undefined => {
    const [a, b, c] = mode === "create" ? [...partsOf(schema), name.trim()] : nameParts(table);
    return a && b && c ? [a, b, c] : undefined;
  });
  const targetName = $derived(target?.join(".") ?? "");

  // The compute it runs on: the frame's choice, unless another is chosen here.
  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const computes = $derived((usable.data?.items ?? []).filter((c) => toChoose(c) && runsSql(c)));
  let runsOn = $state<string>();
  const compute = $derived(
    pickCompute(computes, runsOn ?? storedChoice(ws), wsDefault.isError ? null : wsDefault.data),
  );
  const stopped = $derived(compute !== null && compute.state !== "running");

  /** The step was sent with something missing: only then does an empty field say so. */
  let tried = $state(false);
  const missing = $derived({
    place: local !== undefined && keep === undefined,
    schema: mode === "create" && schema === "",
    name: mode === "create" && name.trim() === "",
    table: mode === "append" && table === "",
  });

  async function check(e: Event) {
    e.preventDefault();
    if (!compute || sending !== undefined) return;
    fileError = undefined;
    tried = true;
    if (Object.values(missing).some(Boolean)) {
      await tick();
      root?.querySelector<HTMLElement>("form [aria-invalid='true']")?.focus();
      return;
    }
    if (local && !(await store(local))) return;
    tried = false;
    step = "check";
    // The same file, read already with these options, or being read: its answers are kept.
    if (reading || (plans.length > 0 && !stale)) void keepFocus();
    else await read();
  }

  /** Uploads the file; from then on it is the volume's. */
  async function store(file: File): Promise<boolean> {
    const to = keep;
    if (!to) return false;
    const mine = turn;
    const stop = new AbortController();
    upload = stop;
    sending = 0;
    storing = false;
    const { UploadFailed, uploadFile } = await import("#lib/catalog/files.ts");
    try {
      await uploadFile(ws, to.id, file.name, file, {
        signal: stop.signal,
        onProgress: (n) => {
          if (mine === turn) sending = Math.floor((n / Math.max(1, file.size)) * 100);
        },
        onComplete: () => {
          if (mine === turn) storing = true;
        },
      });
      if (mine !== turn) return false;
      volId = to.id;
      volume = to.full_name;
      path = file.name;
      local = undefined;
      remember();
      return true;
    } catch (e) {
      if (mine !== turn) return false;
      const failed = e instanceof UploadFailed ? e : undefined;
      const cause = failed ? failed.error : e;
      if (failed?.step === "insecure") fileError = m.uploadInsecure();
      else if (failed?.step === "too_large") fileError = m.tooLarge();
      else if (!stop.signal.aborted) fileError = cause instanceof ApiError ? cause.message : m.uploadFailed();
      return false;
    } finally {
      if (mine === turn) {
        sending = undefined;
        storing = false;
        void keepFocus();
      }
    }
  }

  // The check: the first rows of one version of the file.
  let options = $state<ReadOptions>(optionsFor(asked.path));
  /** What the rows on the page were read with, and the version of the file: a load names the same one. */
  let readAs = $state<string>();
  let version = $state<string>();
  let noVersion = $state(false);
  let changed = $state(false);
  let readId = $state<string>();
  let runError = $state<unknown>();
  let starting = $state(false);
  const readRun = createQuery(() => loadQuery(ws, readId));
  const readDone = $derived(readRun.data?.state === "succeeded");
  const readFailed = $derived(ended(readRun.data) && !readDone);
  const reading = $derived(starting || (readId !== undefined && !readRun.isError && !ended(readRun.data)));
  const result = createInfiniteQuery(() => previewQuery(ws, readId ?? "", readDone));
  const rows = $derived((result.data?.pages ?? []).flatMap((p) => p.rows).slice(0, PREVIEW_ROWS));
  /** A row over the server's page limit came as a page of its own: said, as the SQL page does. */
  const oversized = $derived((result.data?.pages ?? []).some((p) => p.oversized_row));
  const resultColumns = $derived(result.data?.pages[0]?.columns ?? []);
  const values = $derived(resultColumns.map((_, i) => rows.map((r) => cellText(r[i]))));
  const stale = $derived(changed || (readAs !== undefined && readAs !== JSON.stringify(loadFormat(options))));
  let plans = $state<ColumnPlan[]>([]);

  // Every page up to 1,000 rows, then one plan per column from the rows read. A page that fails stops the reading: the
  // error below offers the retry.
  const readMore = $derived(result.hasNextPage && rows.length < PREVIEW_ROWS);
  $effect(() => {
    if (readMore && !result.isFetchingNextPage && !result.isFetchNextPageError) void result.fetchNextPage();
  });
  $effect(() => {
    if (!readDone || result.isPending || readMore || plans.length > 0 || rows.length === 0) return;
    plans = resultColumns.map((c, i) => {
      const type = suggestType(values[i] ?? [], c.type);
      return { name: c.name, read: c.type, type: loadType(type) ?? type };
    });
  });

  /** Read as this type, or one with room for all its values: nothing to check. */
  const keepsType = (c: ColumnPlan) => c.type === (loadType(c.read) ?? c.read);
  const bad = $derived(plans.map((c, i) => (keepsType(c) ? { count: 0 } : badValues(values[i] ?? [], c.type))));
  const undecided = $derived(plans.some((c, i) => (bad[i]?.count ?? 0) > 0 && c.choice === undefined));
  const stoppedHere = $derived(plans.some((c, i) => (bad[i]?.count ?? 0) > 0 && c.choice === "stop"));
  // The columns a load writes, and those whose values that do not fit become empty.
  const loadable = $derived(plans.filter((c) => loadType(c.read) !== undefined));
  const emptied = $derived(loadable.filter((c) => c.choice === "empty").map((c) => c.name));

  async function read() {
    if (!compute || starting || asSent) return;
    starting = true;
    runError = undefined;
    // What a load before this read said is about the columns before it.
    writeError = undefined;
    writeId = undefined;
    // Without the old read's id, the effect above cannot fill the columns again from its rows.
    readId = undefined;
    plans = [];
    noVersion = false;
    void keepFocus();
    const format = loadFormat(options);
    const mine = turn;
    const on = compute.name;
    try {
      // Only the address's own file waits for its check: what that found says nothing about one chosen since.
      if ((mine === 0 && !(await checked)) || mine !== turn || volId === undefined) return;
      const found = await currentVersion(ws, volId, path);
      if (mine !== turn) return;
      version = found;
      if (found === undefined) {
        noVersion = true;
        return;
      }
      const load: LoadRequest = {
        compute: on,
        source: { volume: volId, path, version: found },
        format,
        mode: "preview",
      };
      const { id } = await startLoad(ws, load, crypto.randomUUID());
      if (mine !== turn) return;
      readId = id;
      readAs = JSON.stringify(format);
      changed = false;
    } catch (e) {
      if (mine === turn) runError = e;
    } finally {
      if (mine === turn) starting = false;
    }
  }

  // The load.
  /** The rows read are the ones the options ask for, and every misfit has its answer. */
  const ready = $derived(
    compute !== null && target !== undefined && !reading && !stale && !undecided && !stoppedHere && loadable.length > 0,
  );
  let writeId = $state<string>();
  let writeError = $state<unknown>();
  let writing = $state(false);
  const writeRun = createQuery(() => loadQuery(ws, writeId));
  // The key of a load whose answer did not come: a retry of the same request sends it again, so a load the server
  // took is not run twice (a refused load frees its key). A load taken, or another request, starts a new key: a load
  // that failed cannot run again on its old one.
  let writeKey: { of: string; key: string; load: LoadRequest } | undefined;
  // No answer to a start, or a server fault: the load may have been taken. Only that same load is sent again, whatever
  // compute the frame has now, and everything stays as sent, until the server takes it. A retry it refuses (a lost
  // session, too many requests) says nothing about the first one.
  let unanswered = $state(false);
  const busyWriting = $derived(writing || (writeId !== undefined && !ended(writeRun.data)));
  const done = $derived(writeRun.data?.state === "succeeded");
  const asSent = $derived(busyWriting || unanswered || done);
  const unknown = $derived(outcomeUnknown(writeRun.data));
  const failure = $derived(writeRun.data?.error);
  const over = $derived(ended(writeRun.data));

  /** The file an address names is checked before anything reads it. Below every state that `forget` sets: a path that is
   *  refused outright goes there at once. */
  const checked: Promise<boolean> = opensFile ? checkAsked() : Promise.resolve(true);

  async function write() {
    if (!compute || !target || busyWriting || volId === undefined || version === undefined) return;
    const again = unanswered ? writeKey?.load : undefined;
    if (!again && !ready) return;
    writing = true;
    writeError = undefined;
    const mine = turn;
    const load: LoadRequest = again ?? {
      compute: compute.name,
      source: { volume: volId, path, version },
      format: loadFormat(options),
      mode,
      target: { catalog: target[0], schema: target[1], table: target[2] },
      columns: loadColumns(plans),
    };
    const of = JSON.stringify(load);
    if (writeKey?.of !== of) writeKey = { of, key: crypto.randomUUID(), load };
    try {
      const { id } = await startLoad(ws, load, writeKey.key);
      if (mine !== turn) return;
      writeKey = undefined;
      unanswered = false;
      writeId = id;
    } catch (e) {
      if (mine !== turn) return;
      writeError = e;
      if (!(e instanceof ApiError && e.status < 500)) unanswered = true;
    } finally {
      if (mine === turn) {
        writing = false;
        void keepFocus();
      }
    }
  }
  $effect(() => {
    if (over) void keepFocus();
  });
  const fileChanged = $derived(
    !unanswered && (writeError instanceof ApiError ? writeError.errorClass : failure?.class) === FILE_CHANGED,
  );
  /** The file is not the one checked: its new rows are read and checked before anything is loaded. */
  function readChanged() {
    changed = true;
    void read();
  }
  function toColumns() {
    writeId = undefined;
    void keepFocus();
  }

  const progress = $derived(writeRun.data?.progress as { step?: unknown; rows?: unknown } | null | undefined);
  const STEP: Record<string, () => string> = { copy: m.copying, create_table: m.creating, append: m.appending };
  const doing = $derived((typeof progress?.step === "string" ? STEP[progress.step] : undefined)?.() ?? m.writing());
  const added = $derived(
    typeof progress?.rows === "number"
      ? m.rowsAdded({ count: progress.rows, table: targetName })
      : m.added({ table: targetName }),
  );

  // The head of the page.
  const title = $derived.by(() => {
    if (writeId !== undefined) {
      if (done) return m.doneTitle();
      if (unknown || writeRun.isError) return m.unknownTitle();
      return over ? m.failedTitle() : m.loadingTitle();
    }
    if (step === "start" && source) return m.fromKind({ kind: kindName(source) });
    return step === "start" ? m.title() : step === "file" ? m.fileTitle() : m.checkColumns();
  });
  /** One step back on this page, by its own address; a click with a key held opens that as any link does. */
  const stepBack = (go: () => void) => ({
    href: startHref,
    label: m.title(),
    onclick: (e: MouseEvent) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      go();
    },
  });
  const startHref = $derived(resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__new-table" }));
  const back = $derived.by(() => {
    if (step === "start" && source) return { href: startHref, label: m.title() };
    return step === "start" || asSent || writeId !== undefined
      ? { href: resolve("/(app)/w/[ws]/catalog", { ws }), label: m.data() }
      : stepBack(step === "file" ? another : toFile);
  });
  function toFile() {
    step = "file";
    void keepFocus();
  }
  const tableHref = $derived(target ? addressOf(ws, ...target) : "");
</script>

{#snippet select(
  attrs: object,
  value: string,
  choices: readonly (readonly [string, string])[],
  none: string,
  onpick: (v: string) => void,
)}
  <span class="k-select-wrap">
    <select
      class="k-select"
      {...attrs}
      {value}
      disabled={sending !== undefined}
      onchange={(e) => onpick(e.currentTarget.value)}
    >
      {#if value === ""}<option value="" disabled>{none}</option>{/if}
      {#each choices as [v, label] (v)}<option value={v}>{label}</option>{/each}
    </select><Icon name="cd" small />
  </span>
{/snippet}

{#snippet problem(text: string)}
  <div class="k-error" role="alert">
    <Icon name="err" />
    <p>{text}</p>
  </div>
{/snippet}

{#snippet mayBeThere()}
  <p>{m.outcomeUnknown({ table: targetName })}</p>
  <div class="ad-row">
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an object page's address, built by addressOf -->
    <a class={["k-btn", unknown && "k-btn--primary"]} href={tableHref}>{m.openTable()}</a>
    <button class="k-btn" type="button" onclick={another}>{m.startOver()}</button>
  </div>
{/snippet}

<div class="k-page">
  <div class="ad-page" bind:this={root}>
    <PageHead {title} {back} />
    {#if writeId !== undefined}{@render load()}
    {:else if step === "start" && source}
      {#key source}
        <Lazy load={connections} loading={Loading}>
          {#snippet children(SourceConnections)}<SourceConnections {ws} kind={source} />{/snippet}
        </Lazy>
      {/key}
    {:else if step === "start"}{@render start()}
    {:else if step === "file"}{@render file()}
    {:else}{@render columns()}{/if}
  </div>
</div>
{#if naming}<NewVolume
    {ws}
    bind:open={naming}
    onmade={(v) => {
      made = v;
      place = v.id;
    }}
  />{/if}

{#snippet start()}
  <div class="ad-stack">
    {#if fileError}{@render problem(fileError)}{/if}
    <input
      bind:this={fileInput}
      type="file"
      hidden
      aria-label={m.chooseFile()}
      accept=".csv,.tsv,.tab,.json,.jsonl,.ndjson,.parquet,.pq"
      onchange={picked}
    />
    <ul class="k-list">
      <ListRow icon="file" name={phone.current ? m.phoneFile() : m.computerFile()} line={m.fileLimits()} end={choose} />
      <ListRow
        icon="folder"
        name={m.volumeFile()}
        line={m.volumeFileLine()}
        href={resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: "" })}
      />
      <ListRow
        icon="db"
        name={kindName("postgres")}
        line={FOREIGN_CATALOGS_SERVED ? m.postgresLine() : undefined}
        href={FOREIGN_CATALOGS_SERVED ? `${startHref}?from=postgres` : undefined}
        end={FOREIGN_CATALOGS_SERVED ? undefined : m.notYet()}
      />
      <ListRow icon="db" name={kindName("kafka")} end={m.notYet()} />
      <ListRow icon="db" name={m.s3()} end={m.notYet()} />
    </ul>
  </div>
{/snippet}
{#snippet choose()}
  <div class="ad-foot actions--bar">
    <button class="k-btn k-btn--primary" type="button" onclick={() => fileInput?.click()}>{m.chooseFile()}</button>
  </div>
{/snippet}

{#snippet fileRow(line: string, change?: () => void)}
  {#snippet end()}<button class="k-btn k-btn--ghost" type="button" onclick={change}>{m.change()}</button>{/snippet}
  <ul class="k-list"><ListRow icon="file" name={fileName} {line} end={change ? end : undefined} /></ul>
{/snippet}

{#snippet file()}
  <form class="ad-stack ad-stack--wide" novalidate onsubmit={check}>
    {@render fileRow(
      local ? dataBytes(local.size, locale()) : m.fileIn({ volume }),
      sending === undefined ? another : undefined,
    )}
    <div class="ad-stack">
      {#if local}
        <div class="ad-beside">
          <Field label={m.keepIn()} error={tried && missing.place ? m.volumeNeeded() : undefined}>
            {#snippet control(attrs)}
              {@render select(
                attrs,
                keep?.id ?? "",
                places.map((p) => [p.id, p.mine ? m.myFiles() : p.full_name]),
                m.chooseVolume(),
                (v) => (place = v),
              )}
            {/snippet}
          </Field>
          <button class="k-btn" type="button" disabled={sending !== undefined} onclick={() => (naming = true)}>
            {m.newVolume()}
          </button>
        </div>
        {#if placeList.isError && !placeList.isFetchNextPageError}
          <ErrorState read error={placeList.error} onRetry={() => placeList.refetch()} />
        {:else}<More list={placeList} label={m.moreVolumes()} />{/if}
      {/if}
      <ChoiceRows
        label={m.rowsIn()}
        value={mode}
        disabled={sending !== undefined}
        onchoose={(v) => (mode = v)}
        choices={[
          { value: "create", label: m.newTable() },
          { value: "append", label: m.ownTable(), line: m.byName() },
        ]}
      />
      {#if mode === "create"}
        <div class="k-form-row">
          <Field label={m.schema()} error={tried && missing.schema ? m.schemaNeeded() : undefined}>
            {#snippet control(attrs)}
              {@render select(
                attrs,
                schema,
                rooms.map((r) => [r, partsOf(r).join(".")]),
                m.chooseSchema(),
                (v) => (room = v),
              )}
            {/snippet}
          </Field>
          <Field label={m.name()} error={tried && missing.name ? m.nameNeeded() : undefined}>
            {#snippet control(attrs)}
              <input
                class="k-input"
                {...attrs}
                autocomplete="off"
                spellcheck="false"
                disabled={sending !== undefined}
                bind:value={name}
              />
            {/snippet}
          </Field>
        </div>
        {#if roomList.isError && !roomList.isFetchNextPageError}
          <ErrorState read error={roomList.error} onRetry={() => roomList.refetch()} />
        {:else}<More list={roomList} label={m.moreSchemas()} />{/if}
      {:else if tableList.isPending}
        <Loading />
      {:else if tableList.isError && !tableList.isFetchNextPageError}
        <ErrorState read error={tableList.error} onRetry={() => tableList.refetch()} />
      {:else}
        {#if tables.length === 0 && !tableList.hasNextPage}
          <p class="muted">{m.noTables()}</p>
        {:else}
          <Field label={m.table()} error={tried && missing.table ? m.tableNeeded() : undefined}>
            {#snippet control(attrs)}
              {@render select(
                attrs,
                table,
                tables.map((t) => [t, t]),
                m.chooseTable(),
                (v) => (table = v),
              )}
            {/snippet}
          </Field>
        {/if}
        <More list={tableList} label={m.moreTables()} />
      {/if}
      {#if compute && computes.length > 1}
        <Field label={m.runsOn()}>
          {#snippet control(attrs)}
            {@render select(
              attrs,
              compute.name,
              computes.map((c) => [c.name, c.name]),
              "",
              (v) => (runsOn = v),
            )}
          {/snippet}
        </Field>
      {/if}
      {#if compute && stopped}<p class="muted">{m.starts({ compute: compute.name })}</p>{/if}
    </div>
    {#if fileError}{@render problem(fileError)}{/if}
    {#if sending !== undefined}
      <div class="ad-stack">
        <p role="status">
          {storing ? m.storing({ name: fileName }) : m.uploading({ name: fileName, percent: sending })}
        </p>
        <progress max="100" value={sending} aria-label={fileName}></progress>
        <p class="muted">{m.stay()}</p>
        {#if !storing}
          <div><button class="k-btn" type="button" onclick={() => upload?.abort()}>{m.stopUpload()}</button></div>
        {/if}
      </div>
    {:else if usable.isError}
      <ErrorState read error={usable.error} onRetry={() => usable.refetch()} />
    {:else if usable.data && computes.length === 0}
      <Empty title={m.noCompute()} body={m.noComputeBody()} heading={2} />
    {:else}
      <div class="ad-foot actions--bar">
        <button class="k-btn k-btn--primary" type="submit" disabled={compute === null}>{m.checkColumns()}</button>
      </div>
    {/if}
  </form>
{/snippet}

{#snippet columns()}
  <div class="ad-stack ad-stack--wide">
    {@render fileRow(m.goesInto({ table: targetName }), asSent ? undefined : toFile)}
    {#if reading}
      <p role="status">{m.reading()}</p>
    {:else}
      {#if runError}
        <ErrorState error={runError} onRetry={read} />
      {:else if readRun.isError}
        <ErrorState read error={readRun.error} onRetry={() => readRun.refetch()} />
      {:else if noVersion}
        {@render problem(m.noVersion())}
      {:else if readFailed}
        {@render problem(readRun.data?.error?.message ?? m.readFailed())}
      {:else if readDone && result.isError}
        <ErrorState
          read
          error={result.error}
          onRetry={() =>
            previewGone(result.error)
              ? read()
              : result.isFetchNextPageError
                ? result.fetchNextPage()
                : result.refetch()}
        />
      {:else if readDone && (result.isPending || readMore)}
        <Loading />
      {:else if readDone && rows.length === 0}
        <Empty title={m.noRows()} body={m.noRowsBody()} heading={2} />
      {/if}
      {#if plans.length > 0 || readFailed || (readDone && !result.isPending && !result.isError && rows.length === 0)}
        <CheckColumns
          bind:options
          bind:plans
          {bad}
          {values}
          {oversized}
          {stale}
          checked={rows.length}
          disabled={asSent}
        />
        {#if stale || plans.length === 0}
          <div>
            <button class={["k-btn", plans.length === 0 && "k-btn--primary"]} type="button" onclick={read}>
              {m.readAgain()}
            </button>
          </div>
        {/if}
      {/if}
      {#if fileChanged}
        {@render changedFile()}
      {:else if writeError}
        <div class="ad-stack">
          <ErrorState error={writeError} onRetry={ready || unanswered ? write : undefined} />
          {#if unanswered}{@render mayBeThere()}{/if}
        </div>
      {/if}
      {#if plans.length > 0 && !fileChanged}
        {#if writing}
          <p role="status">{m.writing()}</p>
        {:else if stoppedHere}
          <p role="status">{m.stopped()}</p>
        {:else if undecided}
          <p class="muted">{m.chooseFirst()}</p>
        {:else if compute && stopped && !asSent}
          <p class="muted">{m.loadStarts({ compute: compute.name })}</p>
        {/if}
        <div class="ad-foot actions--bar">
          <button
            class="k-btn k-btn--primary"
            type="button"
            disabled={writing || !(ready || unanswered)}
            onclick={write}
          >
            {m.load()}
          </button>
        </div>
      {/if}
    {/if}
  </div>
{/snippet}

{#snippet changedFile()}
  <div class="k-error" role="alert">
    <Icon name="err" />
    <p>{m.fileChanged()}</p>
    <div class="acts">
      <button class="k-btn k-btn--primary" type="button" onclick={readChanged}>{m.readAgain()}</button>
    </div>
  </div>
{/snippet}

{#snippet load()}
  <div class="ad-stack ad-stack--wide">
    {#if done}
      <div class="ad-said" role="status">
        <Icon name="check" />
        <h2>{added}</h2>
        {#if emptied.length > 0}<p>{m.emptied({ columns: emptied.join(", ") })}</p>{/if}
      </div>
      <div class="ad-foot actions--bar">
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an object page's address, built by addressOf -->
        <a class="k-btn k-btn--primary" href={tableHref}>{m.openTable()}</a>
      </div>
      <ul class="k-list">
        <ListRow
          icon="code"
          name={m.queryTable()}
          href={`${resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" })}?from=${encodeURIComponent(addressName(target ?? []) ?? targetName)}`}
        />
        <ListRow icon="users" name={m.giveAccess()} href={`${tableHref}?tab=grants`} />
        <ListRow icon="file" name={m.loadAnother()} onselect={another} />
      </ul>
    {:else}
      {@render fileRow(m.into({ table: targetName }))}
      {#if writeRun.isError}
        <!-- The load was sent; only its status read failed, so the retry asks again and never sends it again. -->
        <div class="ad-stack">
          <ErrorState read error={writeRun.error} onRetry={() => writeRun.refetch()} />
          {@render mayBeThere()}
        </div>
      {:else if unknown}
        <div class="ad-stack" role="alert">{@render mayBeThere()}</div>
        {@render support()}
      {:else if !over}
        <div class="ad-stack">
          <p role="status">{doing}</p>
          <p class="muted">{m.mayLeave()}</p>
        </div>
      {:else if fileChanged}
        {@render changedFile()}
      {:else}
        <div class="k-error" role="alert">
          <Icon name="err" />
          <h2>{failure?.message ?? m.writeFailed()}</h2>
          <p>{m.kept({ volume })}</p>
          <div class="acts">
            <button class="k-btn k-btn--primary" type="button" onclick={another}>{m.chooseAnother()}</button>
            <button class="k-btn" type="button" onclick={toColumns}>{m.backToColumns()}</button>
          </div>
        </div>
        {@render support()}
      {/if}
    {/if}
  </div>
{/snippet}

{#snippet support()}
  {#if failure}
    <details>
      <summary>{m.support()}</summary>
      <p><code>{[failure.class, failure.support_id, writeId].filter(Boolean).join(" ")}</code></p>
    </details>
  {/if}
{/snippet}

<style>
  .ad-said {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: var(--space-1) var(--space-3);
  }
  .ad-said > :global(.i) {
    margin-top: 2px;
    color: var(--ok);
  }
  .ad-said > p {
    grid-column: 2;
  }
  h2 {
    margin: 0;
    font: 600 16px/22px var(--font-text);
    overflow-wrap: anywhere;
  }
  summary {
    color: var(--muted);
    cursor: pointer;
  }
  code {
    overflow-wrap: anywhere;
  }
  @media (max-width: 767px) {
    summary {
      min-height: 44px;
      align-content: center;
    }
  }
</style>
