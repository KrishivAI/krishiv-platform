<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Load data, `/w/{ws}/catalog/__new-table` (the catch-all catalog route shows it and sets its title: a route of its
     own adds to every page's first JavaScript).
     First the source: a volume's file, named or uploaded part by part, kept in the address (`?volume=&path=`) so a
     reload loses nothing. Then one page: a preview load of the first 1,000 rows on the person's compute, with a type
     proposed for each text column and "Change columns" to correct them; where the rows go; and what the load will do.
     A type that would turn sampled values into NULL is raised with the count and an example, and the person chooses
     (empty, text, or stop): nothing is coerced silently. The load names the file's version that was previewed, goes
     with an Idempotency-Key, and ends here with what to do next. The server writes the SQL. -->
<script lang="ts">
  import { tick } from "svelte";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import {
    badValues,
    ENCODINGS,
    optionsFor,
    PREVIEW_ROWS,
    SEPARATORS,
    suggestType,
    tableNameFor,
    insideVolume,
    loadColumns,
    loadFormat,
    loadType,
    typesFor,
    writtenType,
    type BadChoice,
    type ColumnPlan,
    type ReadOptions,
    type WriteMode,
  } from "#lib/catalog/newtable.ts";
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
  import { addressOf } from "#lib/catalog/address.ts";
  import { lookupQuery, nameParts } from "#lib/catalog/objects.ts";
  import { cellText } from "#lib/catalog/sample.ts";
  import { storedChoice } from "#lib/computes/current.svelte.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/newtable.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  /** Rows the grid draws; the check covers every row read. */
  const SHOWN_ROWS = 50;

  const client = useQueryClient();
  let { ws }: { ws: string } = $props();

  /** A pressed button that the page takes away would drop the keyboard's place: it goes to this element instead. A
      focus the person has put elsewhere stays. */
  async function keepFocus(id: string) {
    await tick();
    if (document.activeElement === null || document.activeElement === document.body)
      document.getElementById(id)?.focus();
  }

  // Step 1: the file, from the address.
  const opened = { volume: page.url.searchParams.get("volume") ?? "", path: page.url.searchParams.get("path") ?? "" };
  /** Where the table goes, when the page was opened from a schema. */
  const into = nameParts(page.url.searchParams.get("into") ?? "");
  let volume = $state(opened.volume);
  let path = $state(opened.path);
  const volumeParts = $derived(nameParts(volume));
  /** The volume's id, which a load names. Set wherever a file is chosen. */
  let volId: string | undefined;
  let step = $state<1 | 2>(opened.volume !== "" && opened.path !== "" ? 2 : 1);
  let volumeInput = $state(opened.volume);
  let pathInput = $state("");
  let fileError = $state<string>();
  let sending = $state<{ name: string; percent: number }>();
  let failedFile = $state<File>();

  /** The file an address names is checked as step 1 checks a typed one, before anything reads it. */
  let checked: Promise<boolean> = Promise.resolve(true);
  /** Grows when the person goes back for another file or names or sends one: what still runs for the file before it
      changes nothing more, not even the error shown. */
  let turn = 0;
  async function checkOpened(): Promise<boolean> {
    if (usablePath(path)) {
      const id = await volumeId(volume, 0).catch((e: unknown) => refused(e, 0));
      if (turn > 0) return false;
      volId = id;
      if (id !== undefined) return true;
    }
    pathInput = path;
    targetTable = "";
    step = 1;
    return false;
  }
  const refused = (e: unknown, mine: number) => {
    if (mine === turn) fileError = e instanceof ApiError ? e.message : m.uploadFailed();
    return undefined;
  };
  function usablePath(file: string): boolean {
    if (insideVolume(file)) return true;
    fileError = m.notInside();
    return false;
  }

  async function volumeId(name: string, mine: number): Promise<string | undefined> {
    try {
      const found = (await client.fetchQuery(lookupQuery(ws, name, "volume"))).items[0];
      if (found?.kind === "volume") return found.id;
    } catch (e) {
      if (!(e instanceof ApiError) || e.status !== 404) throw e;
    }
    if (mine === turn) fileError = m.notVolume({ name });
    return undefined;
  }

  /** Keeps the file in the address, so a reload or a shared link opens on it. */
  function remember() {
    const url = new URL(page.url.href);
    for (const [key, value] of [
      ["volume", volume],
      ["path", path],
    ]) {
      if (value === "") url.searchParams.delete(key);
      else url.searchParams.set(key, value);
    }
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, shallow: true });
  }

  async function choose(name: string, file: string, vol: string) {
    volId = vol;
    volume = name;
    path = file;
    checked = Promise.resolve(true);
    remember();
    options = optionsFor(file);
    plans = [];
    editing = false;
    aim();
    step = 2;
    void keepFocus("nt-preview");
    await read();
  }

  async function useNamed() {
    fileError = undefined;
    const name = volumeInput.trim();
    const file = pathInput.trim().replace(/^\/+/, "");
    if (name === "" || file === "") return;
    const mine = ++turn;
    if (!usablePath(file)) return;
    try {
      const vol = await volumeId(name, mine);
      if (vol !== undefined && mine === turn) await choose(name, file, vol);
    } catch (e) {
      refused(e, mine);
    }
  }

  let UploadFailed: typeof import("#lib/catalog/files.ts").UploadFailed | undefined;
  let uploadFile: typeof import("#lib/catalog/files.ts").uploadFile;

  async function send(file: File) {
    fileError = undefined;
    failedFile = undefined;
    const name = volumeInput.trim();
    if (name === "") return;
    const mine = ++turn;
    try {
      const vol = await volumeId(name, mine);
      if (vol === undefined || mine !== turn) return;
      sending = { name: file.name, percent: 0 };
      // The upload code is the Files tab's chunk, loaded only when a file is sent (the page's size budget).
      ({ UploadFailed, uploadFile } = await import("#lib/catalog/files.ts"));
      await uploadFile(ws, vol, file.name, file, {
        onProgress: (n) => (sending = { name: file.name, percent: Math.floor((n / Math.max(1, file.size)) * 100) }),
      });
      sending = undefined;
      await choose(name, file.name, vol);
    } catch (e) {
      if (mine !== turn) return;
      sending = undefined;
      failedFile = file;
      const stop = UploadFailed && e instanceof UploadFailed ? e : undefined;
      if (stop?.step === "insecure") fileError = m.uploadInsecure();
      else refused(stop ? stop.error : e, mine);
    }
  }

  function picked(e: Event & { currentTarget: HTMLInputElement }) {
    const file = e.currentTarget.files?.[0];
    e.currentTarget.value = "";
    if (file) void send(file);
  }

  function another() {
    turn++;
    starting = false;
    version = undefined;
    readAs = undefined;
    runError = undefined;
    noVersion = false;
    changed = false;
    path = "";
    remember();
    step = 1;
    plans = [];
    readId = undefined;
    // Starting over is the person's own choice to load again, also after a load whose outcome is unknown.
    unknown = [];
    writeId = undefined;
    written = undefined;
    writeError = undefined;
    unanswered = false;
    // The next file gets a table of its own: its rows must not go into the one named for this file.
    targetTable = "";
    mode = "create";
    void keepFocus("nt-volume");
  }

  // The compute, as the Sample tab picks it (the frame's choice).
  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const compute = $derived(pickCompute(usable.data?.items ?? [], storedChoice(ws), wsDefault.data));
  const stopped = $derived(compute !== null && compute.state !== "running");

  // Step 2: the preview.
  let options = $state<ReadOptions>(optionsFor(opened.path));
  /** What the preview on the page read, and the version of the file it read: a write names the same one. */
  let readAs = $state<string>();
  let version = $state<string>();
  let noVersion = $state(false);
  let changed = $state(false);
  let readId = $state<string>();
  let runError = $state<unknown>();
  let starting = $state(false);
  const readRun = createQuery(() => loadQuery(ws, readId));
  const readDone = $derived(readRun.data?.state === "succeeded");
  const result = createInfiniteQuery(() => previewQuery(ws, readId ?? "", readDone));
  const rows = $derived((result.data?.pages ?? []).flatMap((p) => p.rows).slice(0, PREVIEW_ROWS));
  /** A row over the server's page limit came as a page of its own: said, as the SQL page does. */
  const oversized = $derived((result.data?.pages ?? []).some((p) => p.oversized_row));
  const resultColumns = $derived(result.data?.pages[0]?.columns ?? []);
  const values = $derived(resultColumns.map((_, i) => rows.map((r) => cellText(r[i]))));
  const stale = $derived(changed || (readAs !== undefined && readAs !== JSON.stringify(loadFormat(options))));
  let plans = $state<ColumnPlan[]>([]);
  /** The options and the column types are open to change: until the first read, and when "Change columns" asks. */
  let editing = $state(false);
  const editOpen = $derived(editing || plans.length === 0 || stale);
  const shownRows = $derived(Array.from({ length: Math.min(SHOWN_ROWS, rows.length) }, (_, r) => r));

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
  /** Columns of a type a load cannot write (binary, nested): shown, and left out of the table. */
  const leftOut = $derived(plans.filter((c) => loadType(c.read) === undefined).map((c) => c.name));
  const undecided = $derived(plans.some((c, i) => (bad[i]?.count ?? 0) > 0 && c.choice === undefined));
  const stoppedHere = $derived(plans.some((c, i) => (bad[i]?.count ?? 0) > 0 && c.choice === "stop"));

  async function read() {
    if (!compute || starting || asSent) return;
    starting = true;
    void keepFocus("nt-preview");
    runError = undefined;
    // What a load before this read said is about the columns before it.
    writeError = undefined;
    writeId = undefined;
    // Without the old read's id, the effect above cannot fill the columns again from its rows.
    readId = undefined;
    plans = [];
    noVersion = false;
    const format = loadFormat(options);
    const mine = turn;
    const on = compute.name;
    try {
      if (!(await checked) || mine !== turn || volId === undefined) return;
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

  function setType(i: number, type: string) {
    const c = plans[i];
    if (c) plans[i] = { ...c, type, choice: undefined };
  }
  function setChoice(i: number, choice: BadChoice) {
    const c = plans[i];
    if (c) plans[i] = { ...c, choice };
  }
  const rounds = $derived(plans.some((c) => !keepsType(c) && c.choice !== "text" && c.type.startsWith("decimal")));
  // A failed read can be run again with the same options.
  const readFailed = $derived(ended(readRun.data) && !readDone);
  const reading = $derived(starting || (readId !== undefined && !ended(readRun.data)));

  // Where it goes.
  let targetCatalog = $state("");
  let targetSchema = $state("");
  let targetTable = $state("");
  let mode = $state<WriteMode>("create");
  /** Proposes the table: in the schema the page was opened from, or else the volume's, named after the file. */
  function aim() {
    if (targetTable !== "") return;
    const [catalog, schema] = into[0] ? into : volumeParts;
    targetCatalog = catalog ?? "";
    targetSchema = schema ?? "";
    targetTable = tableNameFor(path);
  }
  if (opened.volume !== "" && opened.path !== "") {
    aim();
    checked = checkOpened();
  }
  const target = $derived([targetCatalog.trim(), targetSchema.trim(), targetTable.trim()] as const);
  // The columns a load writes, and those whose values that do not fit become empty.
  const loadable = $derived(plans.filter((c) => loadType(c.read) !== undefined));
  const emptied = $derived(loadable.filter((c) => c.choice === "empty").map((c) => c.name));
  const named = $derived(target.every((t) => t !== ""));
  /** The rows read are the ones the options ask for, every misfit has its answer, and a table is named. */
  const ready = $derived(
    compute !== null && named && !reading && !stale && !undecided && !stoppedHere && plans.length > leftOut.length,
  );
  let writeId = $state<string>();
  let writeError = $state<unknown>();
  let writing = $state(false);
  // The target the running statement writes: a later edit of the fields must not change where success leads.
  let written = $state<readonly [string, string, string]>();
  const writeRun = createQuery(() => loadQuery(ws, writeId));

  /** What a load puts where: this version of the file, into this table (names compare without case). */
  const placeOf = (of: string | undefined, to: readonly string[]) =>
    JSON.stringify([of, ...to.map((t) => t.toLowerCase())]);
  // The loads whose outcome nobody knows. The same rows into the same table are not offered again, whatever the
  // columns, compute or mode: they could be there already. Another table, or starting over, is a new load.
  let unknown = $state<string[]>([]);
  let writtenPlace = "";
  const held = $derived(unknown.includes(placeOf(version, target)));
  $effect(() => {
    if (outcomeUnknown(writeRun.data) && !unknown.includes(writtenPlace)) unknown.push(writtenPlace);
  });

  // The key of a load whose answer did not come: a retry of the same request sends it again, so a load the server
  // took is not run twice (a refused load frees its key). A load taken, or another request, starts a new key: a load
  // that failed cannot run again on its old one.
  let writeKey: { of: string; key: string; load: LoadRequest } | undefined;
  // No answer to a start, or a server fault: the load may have been taken. Only that same load is sent again, whatever
  // compute the frame has now, and its table and mode stay as sent, until the server takes it. A retry it refuses (a
  // lost session, too many requests) says nothing about the first one.
  let unanswered = $state(false);
  async function write() {
    if (!compute || busyWriting || held || !named || volId === undefined || version === undefined) return;
    const again = unanswered ? writeKey?.load : undefined;
    if (!again && !ready) return;
    writing = true;
    void keepFocus("nt-before");
    writeError = undefined;
    writeId = undefined;
    const to = target;
    const place = placeOf(version, to);
    const next: LoadRequest = {
      compute: compute.name,
      source: { volume: volId, path, version },
      format: loadFormat(options),
      mode,
      target: { catalog: to[0], schema: to[1], table: to[2] },
      columns: loadColumns(plans),
    };
    const load = again ?? next;
    const of = JSON.stringify(load);
    if (writeKey?.of !== of) writeKey = { of, key: crypto.randomUUID(), load };
    try {
      const { id } = await startLoad(ws, load, writeKey.key);
      writeKey = undefined;
      unanswered = false;
      written = to;
      writtenPlace = place;
      writeId = id;
    } catch (e) {
      writeError = e;
      if (!(e instanceof ApiError && e.status < 500)) unanswered = true;
    } finally {
      writing = false;
    }
  }
  const busyWriting = $derived(writing || (writeId !== undefined && !ended(writeRun.data)));
  const done = $derived(writeRun.data?.state === "succeeded");
  const asSent = $derived(busyWriting || unanswered || done);
  $effect(() => {
    if (done) void keepFocus("nt-after");
  });
  const at = $derived(step === 1 ? 1 : busyWriting || done ? 3 : 2);
  const writeFailure = $derived(writeRun.data?.state === "failed" ? writeRun.data.error : undefined);
  const fileChanged = $derived(
    !unanswered && (writeError instanceof ApiError ? writeError.errorClass : writeFailure?.class) === FILE_CHANGED,
  );
  /** The file is not the one previewed: its new rows are read and checked before anything is loaded. */
  function previewAgain() {
    changed = true;
    void read();
  }
  const STEP_LABEL: Record<string, () => string> = {
    copy: m.copying,
    create_table: m.creating,
    append: m.appending,
  };
  const progress = $derived.by(() => {
    const now = (writeRun.data?.progress as { step?: unknown } | null | undefined)?.step;
    return (typeof now === "string" ? STEP_LABEL[now] : undefined)?.() ?? m.writing();
  });
  const SEP_LABEL: Record<string, () => string> = {
    ",": m.sepComma,
    ";": m.sepSemicolon,
    "\t": m.sepTab,
    "|": m.sepPipe,
  };
  const MODE_LABEL: Record<WriteMode, () => string> = { create: m.modeCreate, append: m.modeAppend };
  const ACTION_LABEL: Record<WriteMode, () => string> = { create: m.create, append: m.append };
</script>

<div class="k-page k-page--wide">
  <PageHead
    title={m.title()}
    lead={step === 1 ? m.leadSource() : m.fileIn({ path, volume })}
    back={{ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: m.catalogHome() }}
    actions={step === 2 && !done ? headActions : undefined}
  />
  {#snippet headActions()}
    <button class="k-btn" type="button" onclick={another} disabled={asSent}>{m.chooseAnother()}</button>
  {/snippet}
  <ol class="k-steps n-steps" aria-label={m.stepsLabel()}>
    {#each [step === 1 ? m.stepSource() : m.stepSourceIs({ file: path
                .split("/")
                .at(-1) ?? path }), m.stepCheck(), m.stepLoad()] as label, i (i)}
      <li class:done={at > i + 1 || done} aria-current={at === i + 1 && !done ? "step" : undefined}>{label}</li>
    {/each}
  </ol>

  {#if step === 1}
    <section class="k-panel n-source">
      <div class="k-panel-body n-form">
        <Field label={m.volume()} id="nt-volume" help={m.volumeHelp()}>
          {#snippet control(attrs)}
            <input class="k-input" {...attrs} bind:value={volumeInput} placeholder="main.raw.landing" />
          {/snippet}
        </Field>
        <div class="n-row">
          <label
            class="k-btn k-btn--primary n-pick"
            class:n-disabled={volumeInput.trim() === "" || sending !== undefined}
          >
            {m.upload()}
            <input
              class="n-input"
              type="file"
              accept=".csv,.tsv,.tab,.json,.jsonl,.ndjson,.parquet,.pq"
              disabled={volumeInput.trim() === "" || sending !== undefined}
              onchange={picked}
            />
          </label>
          <HelpTip topic={m.upload()} help={m.uploadHelp()} />
          {#if sending}<span role="status">{m.uploading(sending)}</span>{/if}
        </div>
        <form
          class="k-form-row"
          onsubmit={(e) => {
            e.preventDefault();
            void useNamed();
          }}
        >
          <Field label={m.orPath()}>
            {#snippet control(attrs)}
              <input class="k-input" {...attrs} bind:value={pathInput} placeholder="incoming/orders.csv" />
            {/snippet}
          </Field>
          <button
            class="k-btn"
            type="submit"
            disabled={volumeInput.trim() === "" || pathInput.trim() === "" || sending !== undefined}
          >
            {m.useFile()}
          </button>
        </form>
        {#if fileError}
          <div role="alert" class="n-err">
            <p>{fileError}</p>
            {#if failedFile}
              {@const again = failedFile}
              <button class="k-btn k-btn--sm" type="button" onclick={() => send(again)}>{m.uploadAgain()}</button>
            {/if}
          </div>
        {/if}
      </div>
    </section>
  {:else}
    <div class="k-cols">
      <div class="n-stack">
        <!-- While a load runs, or may run, its columns, table and mode stay as sent: what it says at its end is about them. -->
        <section class="k-panel" aria-labelledby="nt-preview">
          <div class="k-panel-head">
            <h2 id="nt-preview" tabindex="-1">{m.preview()}</h2>
            <span class="n-grow"></span>
            {#if plans.length > 0 && !stale}
              <button
                class="k-btn k-btn--sm"
                type="button"
                aria-expanded={editing}
                disabled={asSent}
                onclick={() => (editing = !editing)}
              >
                {editing ? m.columnsDone() : m.changeColumns()}
              </button>
            {/if}
          </div>
          <!-- Not one disabled fieldset: the rows stay within the keyboard's reach while they are as sent. -->
          <div class="k-panel-body n-form">
            {#if editOpen}
              <fieldset class="n-set n-form" disabled={asSent}>{@render readOptions()}</fieldset>
            {/if}
            {#if usable.isPending}
              <Loading />
            {:else if usable.isError}
              <ErrorState read error={usable.error} onRetry={() => usable.refetch()} />
            {:else if compute === null}
              <Empty title={m.noCompute()} body={m.noComputeBody()} icon="db" />
            {:else}
              {#if reading}
                <p role="status">{m.reading()}</p>
              {:else if readId === undefined || stale || readFailed}
                <div class="n-row">
                  <button class="k-btn k-btn--primary" type="button" onclick={read} disabled={asSent}>
                    {readId === undefined ? m.read() : m.readAgain()}
                  </button>
                  <span class="n-muted">
                    {stopped ? m.runsOnStopped({ compute: compute.name }) : m.runsOn({ compute: compute.name })}
                  </span>
                </div>
              {/if}
              {@render found()}
            {/if}
          </div>
        </section>

        <section class="k-panel" aria-labelledby="nt-where">
          <div class="k-panel-head"><h2 id="nt-where">{m.where()}</h2></div>
          <fieldset class="k-panel-body n-set n-form" disabled={asSent}>
            <div class="k-form-row n-name">
              <Field label={m.catalog()}>
                {#snippet control(attrs)}<input class="k-input" {...attrs} bind:value={targetCatalog} />{/snippet}
              </Field>
              <Field label={m.schema()}>
                {#snippet control(attrs)}<input class="k-input" {...attrs} bind:value={targetSchema} />{/snippet}
              </Field>
              <Field label={m.table()}>
                {#snippet control(attrs)}<input class="k-input" {...attrs} bind:value={targetTable} />{/snippet}
              </Field>
            </div>
            <fieldset class="n-modes">
              <legend class="k-label n-legend-top">{m.mode()}</legend>
              {#each ["create", "append"] as const as value (value)}
                <label class="k-check">
                  <input type="radio" name="nt-mode" bind:group={mode} {value} />
                  {MODE_LABEL[value]()}
                </label>
              {/each}
            </fieldset>
          </fieldset>
        </section>
      </div>

      {#if done && written}
        <section class="k-panel" aria-labelledby="nt-after">
          <div class="k-panel-head"><h2 id="nt-after" tabindex="-1">{m.after()}</h2></div>
          <div class="k-panel-body n-form">
            <p class="n-line" role="status">{m.loaded({ table: written.join(".") })}</p>
            <!-- eslint-disable svelte/no-navigation-without-resolve -- the SQL page resolved, and addresses built by addressOf -->
            <a
              class="k-btn k-btn--primary"
              href={`${resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" })}?from=${encodeURIComponent(written.join("."))}`}
            >
              {m.queryTable()}
            </a>
            <a href={addressOf(ws, ...written)}>{m.openTable()}</a>
            <a href={`${addressOf(ws, ...written)}?tab=grants`}>{m.giveAccess()}</a>
            <!-- eslint-enable svelte/no-navigation-without-resolve -->
            <button class="k-btn" type="button" onclick={another}>{m.loadAnother()}</button>
          </div>
        </section>
      {:else}
        <section class="k-panel" aria-labelledby="nt-before">
          <div class="k-panel-head"><h2 id="nt-before" tabindex="-1">{m.before()}</h2></div>
          <div class="k-panel-body n-form">
            <dl class="n-facts">
              <div>
                <dt>{m.factFile()}<HelpTip topic={m.factFile()} help={m.fileAsRead()} /></dt>
                <dd>{path}</dd>
              </div>
              <div>
                <dt>{mode === "create" ? m.factCreate() : m.factAppend()}</dt>
                <dd>{named ? target.join(".") : m.nameNeeded()}</dd>
              </div>
              {#if plans.length > 0}
                <div>
                  <dt>{m.factColumns()}</dt>
                  <dd>{m.columnsOf({ count: loadable.length, total: plans.length })}</dd>
                </div>
              {/if}
              {#if compute}
                <div>
                  <dt>{m.factCompute()}</dt>
                  <dd>{compute.name}</dd>
                </div>
              {/if}
            </dl>
            {#if stopped}<p class="n-line">{m.startsCompute()}</p>{/if}
            {#if emptied.length > 0}<p class="n-line">{m.sumEmptied({ columns: emptied.join(", ") })}</p>{/if}
            {@render problems()}
            {#if busyWriting}
              <p class="n-line" role="status">{progress}</p>
            {:else if !held}
              {#if stoppedHere}
                <p class="n-line" role="status">{m.stopped()}</p>
              {:else if undecided}
                <p class="n-line">{m.chooseFirst()}</p>
              {/if}
              <button
                class="k-btn n-load"
                class:k-btn--primary={ready}
                type="button"
                disabled={fileChanged || !(ready || unanswered)}
                onclick={write}
              >
                {ACTION_LABEL[mode]()}
              </button>
            {/if}
          </div>
        </section>
      {/if}
    </div>
  {/if}
</div>

{#snippet readOptions()}
  <div class="k-form-row">
    <Field label={m.format()} help={m.howToReadHelp()}>
      {#snippet control(attrs)}
        <span class="k-select-wrap">
          <select class="k-select" {...attrs} bind:value={options.format}>
            <option value="csv">{m.formatCsv()}</option>
            <option value="json">{m.formatJson()}</option>
            <option value="parquet">{m.formatParquet()}</option>
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
    {#if options.format === "csv"}
      <Field label={m.separator()}>
        {#snippet control(attrs)}
          <span class="k-select-wrap">
            <select class="k-select" {...attrs} bind:value={options.sep}>
              {#each SEPARATORS as s (s)}<option value={s}>{SEP_LABEL[s]?.()}</option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
      <Field label={m.encoding()}>
        {#snippet control(attrs)}
          <span class="k-select-wrap">
            <select class="k-select" {...attrs} bind:value={options.encoding}>
              {#each ENCODINGS as e (e)}<option value={e}>{e}</option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    {/if}
  </div>
  {#if options.format === "csv"}
    <label class="k-check"><input type="checkbox" bind:checked={options.header} /> {m.header()}</label>
  {:else if options.format === "json"}
    <label class="k-check"><input type="checkbox" bind:checked={options.multiLine} /> {m.multiLine()}</label>
  {/if}
{/snippet}

{#snippet found()}
  {#if runError}
    <ErrorState error={runError} onRetry={read} />
  {:else if readRun.isError}
    <ErrorState read error={readRun.error} onRetry={() => readRun.refetch()} />
  {:else if noVersion}
    <p class="n-err" role="alert">{m.noVersion()}</p>
  {:else if readFailed}
    <p class="n-err" role="alert">{readRun.data?.error?.message ?? m.readFailed()}</p>
  {:else if readDone}
    {#if result.isPending}
      <Loading />
    {:else if result.isError}
      <ErrorState
        read
        error={result.error}
        onRetry={() =>
          previewGone(result.error) ? read() : result.isFetchNextPageError ? result.fetchNextPage() : result.refetch()}
      />
    {:else if rows.length === 0}
      <Empty title={m.noRows()} body={m.noRowsBody()} icon="db" />
    {:else if plans.length > 0}
      {#if leftOut.length > 0}
        <p class="k-callout k-callout--warn n-bad">
          <Icon name="warn" />
          {m.leftOut({ count: leftOut.length, columns: leftOut.join(", ") })}
        </p>
      {/if}
      {#each plans as c, i (i)}
        {@const b = bad[i]}
        {#if b?.example}
          <fieldset class="k-callout k-callout--warn n-bad" disabled={asSent}>
            <Icon name="warn" />
            <legend class="n-legend">
              <strong>{m.badTitle({ count: b.count, column: c.name, type: c.type })}</strong>
              {m.badExample(b.example)}
            </legend>
            <div class="acts n-choices">
              {#each [["empty", m.badEmpty( { count: b.count, type: c.type } )], ["text", m.badText()], ["stop", m.badStop()]] as [value, label] (value)}
                <label class="k-check">
                  <input
                    type="radio"
                    name={`nt-bad-${i}`}
                    checked={c.choice === value}
                    onchange={() => setChoice(i, value as BadChoice)}
                  />
                  {label}
                </label>
              {/each}
            </div>
          </fieldset>
        {/if}
      {/each}
      <!-- In the tab order, so the keyboard can scroll the rows. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap n-scroll" tabindex="0" role="region" aria-label={m.preview()}>
        <table class="k-grid" aria-label={m.preview()}>
          <thead>
            <tr>
              {#each plans as c, i (i)}<th scope="col">{c.name}</th>{/each}
            </tr>
            <tr>
              {#each plans as c, i (i)}
                <td>
                  {#if loadType(c.read) === undefined}
                    <span class="n-muted">{m.notLoaded({ type: c.read })}</span>
                  {:else if !editOpen}
                    <span class="n-muted">{writtenType(c)}</span>
                  {:else}
                    <span class="k-select-wrap n-type">
                      <select
                        class="k-select"
                        disabled={asSent}
                        aria-label={m.typeOf({ column: c.name })}
                        aria-invalid={(bad[i]?.count ?? 0) > 0 && c.choice !== "empty" ? "true" : undefined}
                        value={c.type}
                        onchange={(e) => setType(i, e.currentTarget.value)}
                      >
                        {#each typesFor(c.read, c.type) as t (t)}<option value={t}>{t}</option>{/each}
                      </select>
                      <Icon name="cd" small />
                    </span>
                  {/if}
                </td>
              {/each}
            </tr>
          </thead>
          <tbody>
            {#each shownRows as r (r)}
              <tr>
                {#each plans as c, i (i)}
                  {@const t = values[i]?.[r] ?? null}
                  {@const miss = (bad[i]?.count ?? 0) > 0 && t !== null && badValues([t], c.type).count > 0}
                  <td class:n-null={t === null}>
                    <span class:k-squiggle={miss}>{t ?? "NULL"}</span>
                    {#if miss}<span class="n-sr">{m.badCell({ type: c.type })}</span>{/if}
                  </td>
                {/each}
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if oversized}<p class="n-muted">{m.oversizedRow()}</p>{/if}
      {#if rounds}<p class="n-muted">{m.decimalRounds()}</p>{/if}
      <p class="n-muted">{m.shown({ count: Math.min(SHOWN_ROWS, rows.length), total: rows.length })}</p>
    {/if}
  {/if}
{/snippet}

{#snippet mayBeThere()}
  <p>{m.outcomeUnknown({ table: target.join(".") })}</p>
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an object page's address, built by addressOf -->
  <a href={addressOf(ws, ...target)}>{m.openTable()}</a>
  <button class="k-btn k-btn--sm" type="button" onclick={another}>{m.startOver()}</button>
{/snippet}

{#snippet problems()}
  {#if held}
    <div class="n-err" role="alert">{@render mayBeThere()}</div>
  {:else if fileChanged}
    <div class="n-err" role="alert">
      <p>{m.fileChanged()}</p>
      <button class="k-btn k-btn--sm" type="button" onclick={previewAgain}>{m.readChanged()}</button>
    </div>
  {:else if writeError}
    <ErrorState error={writeError} onRetry={ready || unanswered ? write : undefined} />
    {#if unanswered}<div class="n-err">{@render mayBeThere()}</div>{/if}
  {:else if writeRun.isError}
    <!-- The write was sent; only its status read failed, so the retry asks again and never resends it. -->
    <ErrorState read error={writeRun.error} onRetry={() => writeRun.refetch()} />
    <div class="n-err">{@render mayBeThere()}</div>
  {:else if ended(writeRun.data) && !done && !outcomeUnknown(writeRun.data)}
    <p class="n-err" role="alert">{writeFailure?.message ?? m.writeFailed()}</p>
  {/if}
{/snippet}

<style>
  .n-steps {
    margin-block: var(--space-4);
  }
  .n-source {
    max-width: 44rem;
  }
  .n-stack,
  .n-form {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-4);
  }
  .n-set {
    border: 0;
    margin: 0;
    min-width: 0;
  }
  .n-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
    align-items: center;
  }
  .n-grow {
    flex: 1;
  }
  .n-muted,
  .n-null {
    color: var(--muted);
  }
  .n-line {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .n-facts {
    display: grid;
    gap: var(--space-3);
    margin: 0;
  }
  .n-facts dt {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    color: var(--muted);
    font-size: 13px;
  }
  .n-facts dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .n-pick {
    position: relative;
  }
  .n-pick:focus-within {
    outline: 2px solid var(--focus, currentColor);
  }
  .n-disabled {
    opacity: 0.5;
  }
  .n-input {
    position: absolute;
    width: 1px;
    height: 1px;
    opacity: 0;
  }
  .n-err {
    color: var(--err);
    margin: 0;
    overflow-wrap: anywhere;
  }
  .n-bad {
    border: 0;
    margin: 0;
  }
  .n-legend {
    float: left;
    padding: 0;
  }
  .n-modes {
    display: grid;
    gap: var(--space-2);
    border: 0;
    margin: 0;
    padding: 0;
  }
  .n-legend-top {
    padding: 0;
  }
  .n-choices {
    column-gap: var(--space-4);
  }
  /* A choice keeps its round shape next to a label of two lines. */
  .k-check > input {
    flex: none;
  }
  /* Catalog, schema and table stand on one line as soon as they fit. */
  .n-name > :global(.k-field) {
    flex-basis: 9rem;
  }
  /* A type is readable whole, such as decimal(10,2), however narrow its column. */
  .n-type {
    min-width: 10rem;
  }
  .n-scroll {
    overflow: auto;
    max-height: 32rem;
  }
  .n-sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  @media (pointer: coarse), (max-width: 767px) {
    .k-check {
      min-height: var(--ctl-h-touch);
    }
  }
  /* A phone shows the step it is on only; the others stay in the list, so its number is right. */
  @media (max-width: 767px) {
    .n-steps li:not([aria-current="step"]) {
      position: absolute;
      width: 1px;
      height: 1px;
      overflow: hidden;
      clip-path: inset(50%);
    }
    .n-steps li::after {
      display: none;
    }
    .n-load {
      width: 100%;
    }
  }
</style>
