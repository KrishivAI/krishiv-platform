<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Table from a file, `/w/{ws}/catalog/__new-table` (the catch-all catalog route shows it and sets its title: a route of
     its own adds to every page's first JavaScript).
     Three steps. File: a volume's file, named or uploaded part by part, kept in the address
     (`?volume=&path=`) so a reload loses nothing. Columns: `SELECT * FROM read_files(...) LIMIT 1000` on the
     person's compute, the engine's types with a proposal for text columns, each correctable; a type that would turn
     sampled values into NULL is raised with the count and an example, and the person chooses (empty, text, or stop):
     nothing is coerced silently. Target: create, append by name or replace, with the statement shown, which is the
     one sent (with an Idempotency-Key); it ends on the table's page. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import {
    badValues,
    DATE_PATTERNS,
    ENCODINGS,
    optionsFor,
    PREVIEW_ROWS,
    previewText,
    SEPARATORS,
    suggestType,
    tableNameFor,
    insideVolume,
    targetText,
    TYPES,
    volumePath,
    type BadChoice,
    type ColumnPlan,
    type ReadOptions,
    type WriteMode,
  } from "#lib/catalog/newtable.ts";
  import { addressOf, lookupQuery, nameParts } from "#lib/catalog/objects.ts";
  import { cellText } from "#lib/catalog/sample.ts";
  import { storedChoice } from "#lib/computes/current.svelte.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/newtable.ts";
  import { cancelStatement, resultQuery, runStatement, statementQuery } from "#lib/sql/queries.ts";
  import { isTerminal } from "#lib/sql/statement.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  /** Rows the grid draws; the check covers every row read. */
  const SHOWN_ROWS = 50;

  const client = useQueryClient();
  let { ws }: { ws: string } = $props();

  // Step 1: the file, from the address.
  const opened = { volume: page.url.searchParams.get("volume") ?? "", path: page.url.searchParams.get("path") ?? "" };
  let volume = $state(opened.volume);
  let path = $state(opened.path);
  const volumeParts = $derived(nameParts(volume));
  const filePath = $derived(volumePath(volumeParts, path));
  let step = $state<1 | 2 | 3>(opened.volume !== "" && opened.path !== "" ? 2 : 1);
  let volumeInput = $state(opened.volume);
  let pathInput = $state("");
  let fileError = $state<string>();
  let sending = $state<{ name: string; percent: number }>();
  let failedFile = $state<File>();

  /** The file an address names is checked as step 1 checks a typed one, before anything reads it. */
  let checked: Promise<boolean> = Promise.resolve(true);
  async function checkOpened(): Promise<boolean> {
    if (usablePath(path) && (await volumeId(volume).catch(refused)) !== undefined) return true;
    pathInput = path;
    step = 1;
    return false;
  }
  const refused = (e: unknown) => {
    fileError = e instanceof ApiError ? e.message : m.uploadFailed();
    return undefined;
  };
  function usablePath(file: string): boolean {
    if (insideVolume(file)) return true;
    fileError = m.notInside();
    return false;
  }

  async function volumeId(name: string): Promise<string | undefined> {
    try {
      const found = (await client.fetchQuery(lookupQuery(ws, name, "volume"))).items[0];
      if (found?.kind === "volume") return found.id;
    } catch (e) {
      if (!(e instanceof ApiError) || e.status !== 404) throw e;
    }
    fileError = m.notVolume({ name });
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

  async function choose(name: string, file: string) {
    volume = name;
    path = file;
    checked = Promise.resolve(true);
    remember();
    options = optionsFor(file);
    plans = [];
    step = 2;
    await read();
  }

  async function useNamed() {
    fileError = undefined;
    const name = volumeInput.trim();
    const file = pathInput.trim().replace(/^\/+/, "");
    if (name === "" || file === "" || !usablePath(file)) return;
    try {
      if ((await volumeId(name)) !== undefined) await choose(name, file);
    } catch (e) {
      refused(e);
    }
  }

  let UploadFailed: typeof import("#lib/catalog/files.ts").UploadFailed | undefined;
  let uploadFile: typeof import("#lib/catalog/files.ts").uploadFile;

  async function send(file: File) {
    fileError = undefined;
    failedFile = undefined;
    const name = volumeInput.trim();
    if (name === "") return;
    try {
      const vol = await volumeId(name);
      if (vol === undefined) return;
      sending = { name: file.name, percent: 0 };
      // The upload code is the Files tab's chunk, loaded only when a file is sent (the page's size budget).
      ({ UploadFailed, uploadFile } = await import("#lib/catalog/files.ts"));
      await uploadFile(ws, vol, file.name, file, {
        onProgress: (n) => (sending = { name: file.name, percent: Math.floor((n / Math.max(1, file.size)) * 100) }),
      });
      sending = undefined;
      await choose(name, file.name);
    } catch (e) {
      sending = undefined;
      failedFile = file;
      const stop = UploadFailed && e instanceof UploadFailed ? e : undefined;
      if (stop?.step === "insecure") fileError = m.uploadInsecure();
      else refused(stop ? stop.error : e);
    }
  }

  function picked(e: Event & { currentTarget: HTMLInputElement }) {
    const file = e.currentTarget.files?.[0];
    e.currentTarget.value = "";
    if (file) void send(file);
  }

  if (opened.volume !== "" && opened.path !== "") checked = checkOpened();

  function another() {
    path = "";
    remember();
    step = 1;
    plans = [];
    readId = undefined;
  }

  // The compute, as the Sample tab picks it (the frame's choice).
  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const compute = $derived(pickCompute(usable.data?.items ?? [], storedChoice(ws), wsDefault.data));
  const stopped = $derived(compute !== null && compute.state !== "running");

  // Step 2: the preview.
  let options = $state<ReadOptions>(optionsFor(opened.path));
  let readText = $state<string>();
  let readId = $state<string>();
  let runError = $state<unknown>();
  let starting = $state(false);
  const readRun = createQuery(() => statementQuery(ws, readId, () => false));
  const readDone = $derived(readRun.data?.state === "succeeded");
  const result = createInfiniteQuery(() => resultQuery(ws, readId ?? "", readDone));
  const rows = $derived((result.data?.pages ?? []).flatMap((p) => p.rows).slice(0, PREVIEW_ROWS));
  const resultColumns = $derived(result.data?.pages[0]?.columns ?? []);
  const values = $derived(resultColumns.map((_, i) => rows.map((r) => cellText(r[i]))));
  const stale = $derived(readText !== undefined && readText !== previewText(filePath, options));
  let plans = $state<ColumnPlan[]>([]);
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
      const type = suggestType(values[i] ?? [], c.type, options.dates);
      return { name: c.name, read: c.type, type };
    });
  });

  const bad = $derived(
    plans.map((c, i) => (c.type === c.read ? { count: 0 } : badValues(values[i] ?? [], c.type, options.dates))),
  );
  const undecided = $derived(plans.some((c, i) => (bad[i]?.count ?? 0) > 0 && c.choice === undefined));
  const stoppedHere = $derived(plans.some((c, i) => (bad[i]?.count ?? 0) > 0 && c.choice === "stop"));

  async function read() {
    if (!compute || starting) return;
    starting = true;
    runError = undefined;
    // Without the old read's id, the effect above cannot fill the columns again from its rows.
    readId = undefined;
    plans = [];
    const text = previewText(filePath, options);
    try {
      if (!(await checked)) return;
      readId = (await runStatement(ws, text, compute.name)).id;
      readText = text;
    } catch (e) {
      runError = e;
    } finally {
      starting = false;
    }
  }

  async function cancelRead() {
    if (readId) await cancelStatement(ws, readId).catch(() => undefined);
    await readRun.refetch();
  }

  function setType(i: number, type: string) {
    const c = plans[i];
    if (c) plans[i] = { ...c, type, choice: undefined };
  }
  function setChoice(i: number, choice: BadChoice) {
    const c = plans[i];
    if (c) plans[i] = { ...c, choice };
  }
  /** A choice answers the misses of one date pattern: another pattern asks again. */
  function dropChoices() {
    plans = plans.map((c) => (c.type === "date" ? { ...c, choice: undefined } : c));
  }
  const rounds = $derived(plans.some((c) => c.type !== c.read && c.choice !== "text" && c.type.startsWith("decimal")));
  const typesFor = (c: ColumnPlan) => [...new Set([c.read, c.type, ...TYPES])];
  // A failed or cancelled read can be run again with the same options.
  const readEnded = $derived(readRun.data?.state === "failed" || readRun.data?.state === "cancelled");
  const reading = $derived(starting || (readId !== undefined && !isTerminal(readRun.data?.state)));

  // Step 3: the target.
  let targetCatalog = $state("");
  let targetSchema = $state("");
  let targetTable = $state("");
  let mode = $state<WriteMode>("create");
  function toTarget() {
    if (targetTable === "") {
      targetCatalog = volumeParts[0] ?? "";
      targetSchema = volumeParts[1] ?? "";
      targetTable = tableNameFor(path);
    }
    step = 3;
  }
  const target = $derived([targetCatalog.trim(), targetSchema.trim(), targetTable.trim()] as const);
  const named = $derived(target.every((t) => t !== ""));
  const statement = $derived(targetText(target, mode, plans, filePath, options));
  let writeId = $state<string>();
  let writeError = $state<unknown>();
  let writing = $state(false);
  // The target the running statement writes: a later edit of the fields must not change where success leads.
  let written = $state<readonly [string, string, string]>();
  const writeRun = createQuery(() => statementQuery(ws, writeId, () => false));

  // The key of a write whose answer did not come: a retry of the same statement on the same compute sends it again,
  // so a write the server took is not run twice. An answer, or another statement, starts a new key.
  let writeKey: { of: string; key: string } | undefined;
  async function write() {
    if (!compute || writing || !named) return;
    writing = true;
    writeError = undefined;
    const to = target;
    const of = JSON.stringify([statement, compute.name]);
    if (writeKey?.of !== of) writeKey = { of, key: crypto.randomUUID() };
    try {
      writeId = (await runStatement(ws, statement, compute.name, writeKey.key)).id;
      writeKey = undefined;
      written = to;
    } catch (e) {
      writeError = e;
    } finally {
      writing = false;
    }
  }
  $effect(() => {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- an object page's address, built by addressOf
    if (writeRun.data?.state === "succeeded" && written) void goto(addressOf(ws, ...written));
  });
  const busyWriting = $derived(writing || (writeId !== undefined && !isTerminal(writeRun.data?.state)));
  const SEP_LABEL: Record<string, () => string> = {
    ",": m.sepComma,
    ";": m.sepSemicolon,
    "\t": m.sepTab,
    "|": m.sepPipe,
  };
  const MODE_LABEL: Record<WriteMode, () => string> = {
    create: m.modeCreate,
    append: m.modeAppend,
    replace: m.modeReplace,
  };
  const ACTION_LABEL: Record<WriteMode, () => string> = { create: m.create, append: m.append, replace: m.replace };
  const INTRO = { 1: m.intro1, 2: m.intro2, 3: m.intro3 } as const;
</script>

<div class="k-page n-page">
  <div class="k-page-head"><h1>{m.title()}</h1></div>
  <p class="n-muted">{INTRO[step]()}</p>
  <ol class="k-steps" aria-label={m.stepsLabel()}>
    {#each [m.stepFile, m.stepColumns, m.stepTarget] as label, i (i)}
      <li class:done={step > i + 1} aria-current={step === i + 1 ? "step" : undefined}>{label()}</li>
    {/each}
  </ol>

  {#if step === 1}
    <section class="k-panel">
      <div class="k-panel-body n-form">
        <div class="k-field">
          <label for="nt-volume">{m.volume()}</label>
          <input id="nt-volume" class="k-input" bind:value={volumeInput} placeholder="main.raw.landing" />
          <span class="help">{m.volumeHelp()}</span>
        </div>
        <div class="k-field">
          <span class="k-label">{m.upload()}</span>
          <label class="k-btn n-pick" class:n-disabled={volumeInput.trim() === "" || sending !== undefined}>
            {m.upload()}
            <input
              class="n-input"
              type="file"
              accept=".csv,.tsv,.tab,.json,.jsonl,.ndjson,.parquet,.pq"
              disabled={volumeInput.trim() === "" || sending !== undefined}
              onchange={picked}
            />
          </label>
          <span class="help">{m.uploadHelp()}</span>
        </div>
        {#if sending}<p role="status">{m.uploading(sending)}</p>{/if}
        <form
          class="k-field"
          onsubmit={(e) => {
            e.preventDefault();
            void useNamed();
          }}
        >
          <label for="nt-path">{m.orPath()}</label>
          <div class="n-row">
            <input id="nt-path" class="k-input" bind:value={pathInput} placeholder="incoming/orders.csv" />
            <button class="k-btn" type="submit" disabled={volumeInput.trim() === "" || pathInput.trim() === ""}>
              {m.useFile()}
            </button>
          </div>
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
    <section class="k-panel n-file">
      <div class="k-panel-body n-row">
        <Icon name="file" />
        <div class="n-grow">
          <strong class="n-path">{path}</strong>
          <div class="n-muted">{m.fileIn({ volume })}</div>
        </div>
        {#if step === 2}
          <button class="k-btn k-btn--sm" type="button" onclick={another}>{m.chooseAnother()}</button>
        {/if}
      </div>
    </section>
  {/if}

  {#if step === 2}
    <section class="k-panel" aria-labelledby="nt-how">
      <div class="k-panel-head">
        <h2 id="nt-how">{m.howToRead()}</h2>
        <span class="n-muted">{m.howToReadHelp()}</span>
      </div>
      <div class="k-panel-body n-options">
        <div class="k-field">
          <label for="nt-format">{m.format()}</label>
          <span class="k-select-wrap">
            <select id="nt-format" class="k-select" bind:value={options.format}>
              <option value="csv">{m.formatCsv()}</option>
              <option value="json">{m.formatJson()}</option>
              <option value="parquet">{m.formatParquet()}</option>
            </select>
            <Icon name="cd" small />
          </span>
        </div>
        {#if options.format === "csv"}
          <div class="k-field">
            <label for="nt-sep">{m.separator()}</label>
            <span class="k-select-wrap">
              <select id="nt-sep" class="k-select" bind:value={options.sep}>
                {#each SEPARATORS as s (s)}<option value={s}>{SEP_LABEL[s]?.()}</option>{/each}
              </select>
              <Icon name="cd" small />
            </span>
          </div>
          <div class="k-field">
            <label for="nt-enc">{m.encoding()}</label>
            <span class="k-select-wrap">
              <select id="nt-enc" class="k-select" bind:value={options.encoding}>
                {#each ENCODINGS as e (e)}<option value={e}>{e}</option>{/each}
              </select>
              <Icon name="cd" small />
            </span>
          </div>
        {/if}
        {#if options.format !== "parquet"}
          <div class="k-field">
            <label for="nt-dates">{m.dates()}</label>
            <span class="k-select-wrap">
              <select id="nt-dates" class="k-select" bind:value={options.dates} onchange={dropChoices}>
                {#each DATE_PATTERNS as d (d)}<option value={d}>{d}</option>{/each}
              </select>
              <Icon name="cd" small />
            </span>
          </div>
        {/if}
        {#if options.format === "csv"}
          <label class="k-check n-wide"><input type="checkbox" bind:checked={options.header} /> {m.header()}</label>
        {:else if options.format === "json"}
          <label class="k-check n-wide">
            <input type="checkbox" bind:checked={options.multiLine} />
            {m.multiLine()}
          </label>
        {/if}
      </div>
    </section>

    {#if usable.isPending}
      <Loading />
    {:else if usable.isError}
      <ErrorState read error={usable.error} onRetry={() => usable.refetch()} />
    {:else if compute === null}
      <Empty title={m.noCompute()} body={m.noComputeBody()} icon="db" />
    {:else}
      <pre class="n-text"><code>{previewText(filePath, options)}</code></pre>
      <div class="n-row">
        <span class="n-muted">
          {stopped ? m.runsOnStopped({ compute: compute.name }) : m.runsOn({ compute: compute.name })}
        </span>
        {#if reading}
          <span role="status">{m.reading()}</span>
          <button class="k-btn k-btn--sm" type="button" onclick={cancelRead} disabled={!readId}>{m.cancel()}</button>
        {:else if readId === undefined || stale || readEnded}
          <button class="k-btn k-btn--primary" type="button" onclick={read}>
            {readId === undefined ? m.read() : m.readAgain()}
          </button>
        {/if}
      </div>

      {#if runError}
        <ErrorState error={runError} onRetry={read} />
      {:else if readRun.isError}
        <ErrorState read error={readRun.error} onRetry={() => readRun.refetch()} />
      {:else if readRun.data?.state === "failed"}
        <p class="n-err" role="alert">{readRun.data.error?.message ?? m.failed()}</p>
      {:else if readRun.data?.state === "cancelled"}
        <p role="status">{m.cancelled()}</p>
      {:else if readDone}
        {#if result.isPending}
          <Loading />
        {:else if result.isError}
          <ErrorState
            read
            error={result.error}
            onRetry={() => (result.isFetchNextPageError ? result.fetchNextPage() : result.refetch())}
          />
        {:else if rows.length === 0}
          <Empty title={m.noRows()} body={m.noRowsBody()} icon="db" />
        {:else if plans.length > 0}
          {#each plans as c, i (i)}
            {@const b = bad[i]}
            {#if b?.example}
              <fieldset class="k-callout k-callout--warn n-bad">
                <Icon name="warn" />
                <legend class="n-legend">
                  <strong>{m.badTitle({ count: b.count, column: c.name, type: c.type })}</strong>
                  {m.badExample(b.example)}
                </legend>
                <div class="acts">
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
          <div class="k-grid-wrap n-scroll">
            <table class="k-grid" aria-label={m.stepColumns()}>
              <thead>
                <tr>
                  {#each plans as c, i (i)}<th scope="col">{c.name}</th>{/each}
                </tr>
                <tr>
                  {#each plans as c, i (i)}
                    <td>
                      <span class="k-select-wrap">
                        <select
                          class="k-select"
                          aria-label={m.typeOf({ column: c.name })}
                          aria-invalid={(bad[i]?.count ?? 0) > 0 && c.choice !== "empty" ? "true" : undefined}
                          value={c.type}
                          onchange={(e) => setType(i, e.currentTarget.value)}
                        >
                          {#each typesFor(c) as t (t)}<option value={t}>{t}</option>{/each}
                        </select>
                        <Icon name="cd" small />
                      </span>
                    </td>
                  {/each}
                </tr>
              </thead>
              <tbody>
                {#each shownRows as r (r)}
                  <tr>
                    {#each plans as c, i (i)}
                      {@const t = values[i]?.[r] ?? null}
                      {@const miss = bad[i]?.count && t !== null && badValues([t], c.type, options.dates).count > 0}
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
          {#if rounds}<p class="n-muted">{m.decimalRounds()}</p>{/if}
          <p class="n-muted">{m.shown({ count: Math.min(SHOWN_ROWS, rows.length), total: rows.length })}</p>
        {/if}
      {/if}
    {/if}
    <div class="n-nav">
      <button class="k-btn" type="button" onclick={another}>{m.back()}</button>
      <span class="n-grow"></span>
      {#if stoppedHere}<span role="status">{m.stopped()}</span>{:else if undecided}<span>{m.chooseFirst()}</span>{/if}
      <button
        class="k-btn k-btn--primary"
        type="button"
        disabled={plans.length === 0 || stale || undecided || stoppedHere}
        onclick={toTarget}
      >
        {m.nextTarget()}
      </button>
    </div>
  {:else if step === 3}
    <section class="k-panel">
      <div class="k-panel-body n-options">
        <div class="k-field">
          <label for="nt-cat">{m.catalog()}</label>
          <input id="nt-cat" class="k-input" bind:value={targetCatalog} />
        </div>
        <div class="k-field">
          <label for="nt-sch">{m.schema()}</label>
          <input id="nt-sch" class="k-input" bind:value={targetSchema} />
        </div>
        <div class="k-field">
          <label for="nt-tbl">{m.table()}</label>
          <input id="nt-tbl" class="k-input" bind:value={targetTable} />
        </div>
        <fieldset class="n-wide n-modes">
          <legend class="k-label">{m.mode()}</legend>
          {#each ["create", "append", "replace"] as const as value (value)}
            <label class="k-check">
              <input type="radio" name="nt-mode" bind:group={mode} {value} />
              {MODE_LABEL[value]()}
            </label>
          {/each}
        </fieldset>
      </div>
    </section>
    <h2 class="n-h2">{m.statement()}</h2>
    <pre class="n-text" aria-label={m.statement()}><code>{statement}</code></pre>
    {#if !named}<p role="status">{m.nameNeeded()}</p>{/if}
    {#if writeError}
      <ErrorState error={writeError} onRetry={write} />
    {:else if writeRun.isError}
      <!-- The write was sent; only its status read failed, so the retry asks again and never resends it. -->
      <ErrorState read error={writeRun.error} onRetry={() => writeRun.refetch()} />
    {:else if writeRun.data?.state === "failed"}
      <p class="n-err" role="alert">{writeRun.data.error?.message ?? m.failed()}</p>
    {:else if writeRun.data?.state === "cancelled"}
      <p role="status">{m.cancelled()}</p>
    {/if}
    <div class="n-nav">
      <button class="k-btn" type="button" onclick={() => (step = 2)} disabled={busyWriting}>{m.back()}</button>
      <span class="n-grow"></span>
      {#if busyWriting}
        <span role="status">{m.writing()}</span>
        {#if writeId}
          {@const id = writeId}
          <button class="k-btn" type="button" onclick={() => cancelStatement(ws, id).then(() => writeRun.refetch())}>
            {m.cancel()}
          </button>
        {/if}
      {:else}
        <button class="k-btn k-btn--primary" type="button" disabled={!named || compute === null} onclick={write}>
          {ACTION_LABEL[mode]()}
        </button>
      {/if}
    </div>
  {/if}
</div>

<style>
  .n-page {
    display: grid;
    gap: var(--space-4);
    align-content: start;
  }
  .n-form,
  .n-options {
    display: grid;
    gap: var(--space-4);
  }
  .n-options {
    grid-template-columns: repeat(auto-fit, minmax(12rem, 1fr));
  }
  @media (pointer: coarse), (max-width: 767px) {
    .n-page .k-check {
      min-height: var(--ctl-h-touch);
    }
  }
  .n-wide {
    grid-column: 1 / -1;
  }
  .n-row,
  .n-nav {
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
  .n-path,
  .n-text {
    overflow-wrap: anywhere;
  }
  .n-text {
    margin: 0;
    white-space: pre-wrap;
  }
  .n-pick {
    justify-self: start;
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
  .n-scroll {
    overflow: auto;
    max-height: 32rem;
  }
  .n-h2 {
    font: var(--t-section);
    margin: 0;
  }
  .n-sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
</style>
