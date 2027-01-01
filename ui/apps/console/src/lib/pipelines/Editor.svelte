<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The pipeline editor: the files, the open file, the datasets of the last check and its problems. A save makes a new
     version of all files; a check and a deploy work on the saved version, so both save first. -->
<script lang="ts">
  import { leavesSession } from "#lib/session-over.ts";
  import { onDestroy, tick, untrack } from "svelte";
  import { beforeNavigate, goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as c from "#lib/i18n/gen/pipelines-change.ts";
  import * as m from "#lib/i18n/gen/pipelines-edit.ts";
  import * as p from "#lib/i18n/gen/pipelines.ts";
  import "#lib/sql/sql.css";
  import SqlEditor from "#lib/sql/SqlEditor.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import FileTabs from "./FileTabs.svelte";
  import FileTree from "./FileTree.svelte";
  import { graphOf, membersOf } from "./graph.ts";
  import {
    fieldProblems,
    fileChanges,
    managedBy,
    MAX_FILES,
    pathProblem,
    problemsOf,
    PROJECT_FILE,
    sameFiles,
    yamlLine,
  } from "./model.ts";
  import type { Pipeline, PipelineFile, PipelinePlan, Problem } from "./model.ts";
  import { checkPipeline, patchPipeline, pipelineQuery, pipelinesKey, versionQuery } from "./queries.ts";
  import Outline from "./Outline.svelte";
  import { principalInside } from "./people.ts";
  import { changeText, kindText, pathText } from "./text.ts";

  let {
    ws,
    pipeline,
    files,
    from,
    me,
    away,
    onchanging,
  }: {
    ws: string;
    pipeline: Pipeline;
    /** The files of the saved version. */
    files: readonly PipelineFile[];
    /** An earlier version to start from, unsaved. */
    from?: { number: number; files: readonly PipelineFile[] } | undefined;
    me: string | undefined;
    /** It is not known whether the pipeline may still be read: nothing of it is shown, and the text is kept. */
    away: boolean;
    /** Whether what a check would change is shown in place of the files. */
    onchanging: (now: boolean) => void;
  } = $props();

  const uid = $props.id();
  const client = useQueryClient();

  // The editor keeps what it was opened with: a reload of the pipeline elsewhere must not touch the text. A save
  // against a version that is no longer the newest is refused, and the person chooses.
  let base = $state.raw(untrack(() => pipeline));
  let saved = $state.raw(untrack(() => files));
  let draft = $state.raw(untrack(() => from?.files ?? files));
  const first = untrack(() => (draft.find((f) => f.path !== PROJECT_FILE) ?? draft[0])?.path ?? "");
  let tabs = $state.raw<readonly string[]>(first ? [first] : []);
  let active = $state(first);
  // Counts the times the text was replaced from outside the editor: it is then mounted again.
  let epoch = $state(0);

  const readOnly = $derived(base.deleted_at != null || managedBy(base) !== undefined);
  const dirty = $derived(!sameFiles(saved, draft));
  const changed = $derived(new Set(dirty ? fileChanges(saved, draft).map((c) => c.path) : []));
  const paths = $derived(draft.map((f) => f.path));
  const file = $derived(draft.find((f) => f.path === active));

  let saving = $state(false);
  let saveError = $state.raw<unknown>();
  let conflict = $state.raw<{ pipeline: Pipeline; files: readonly PipelineFile[] } | undefined>();
  let checker = $state.raw<AbortController | undefined>();
  let checkError = $state.raw<unknown>();
  let problems = $state.raw<readonly Problem[]>([]);
  let plan = $state.raw<PipelinePlan | undefined>();
  let said = $state("");
  const checking = $derived(checker !== undefined);
  const busy = $derived(saving || checking);
  onDestroy(() => checker?.abort());

  // ---- Files -------------------------------------------------------------------------------------------------------

  let ed: SqlEditor | undefined = $state();
  let side = $state<"none" | "files" | "outline">("none");
  let below = $state(false);
  let opener: HTMLElement | undefined;

  function edit(text: string): void {
    draft = draft.map((f) => (f.path === active ? { ...f, content: text } : f));
    said = "";
  }

  async function open(path: string, at?: Problem): Promise<void> {
    if (!paths.includes(path)) return;
    if (!tabs.includes(path)) tabs = [...tabs, path];
    active = path;
    graph = false;
    // What was pressed is about to be hidden, or has done its work: the focus goes on to the file. To its tab, not its
    // text, which would bring up the keyboard of a phone.
    const move = side === "files" || at !== undefined;
    if (side === "files") {
      side = "none";
      opener = undefined;
    }
    await tick();
    if (move) document.getElementById(`${uid}-panel-tab-${String(tabs.indexOf(path))}`)?.focus();
    const mark = at ?? problems.find((x) => x.file === path && x.line !== undefined);
    if (mark?.line !== undefined) ed?.mark(mark.line, mark.column, at !== undefined);
  }

  function close(path: string): void {
    const i = tabs.indexOf(path);
    tabs = tabs.filter((t) => t !== path);
    if (path === active) active = tabs[Math.min(i, tabs.length - 1)] ?? "";
  }

  const markedLines = $derived(problems.filter((x) => x.file === active && x.line !== undefined));

  let naming = $state<"new" | "rename">("new");
  let nameOpen = $state(false);
  let path = $state("");
  let tried = $state(false);
  let deleting = $state(false);
  const others = $derived(naming === "rename" ? paths.filter((x) => x !== active) : paths);
  const pathWrong = $derived(pathProblem(path.trim(), others));
  const full = $derived(naming === "new" && paths.length >= MAX_FILES);

  function name(what: "new" | "rename"): void {
    naming = what;
    path = what === "rename" ? active : "";
    tried = false;
    nameOpen = true;
  }

  function named(): void {
    tried = true;
    if (pathWrong || full) return;
    const to = path.trim();
    const old = active;
    nameOpen = false;
    if (naming === "new") {
      draft = [...draft, { path: to, content: "" }];
      void open(to).then(() => ed?.focus());
    } else if (to !== old) {
      draft = draft.map((f) => (f.path === old ? { ...f, path: to } : f));
      tabs = tabs.map((t) => (t === old ? to : t));
      problems = problems.map((x) => (x.file === old ? { ...x, file: to } : x));
      active = to;
    }
  }

  function removeFile(): void {
    const gone = active;
    deleting = false;
    close(gone);
    draft = draft.filter((f) => f.path !== gone);
  }

  // ---- Save, check, deploy -----------------------------------------------------------------------------------------

  const details = (error: unknown) => (error instanceof ApiError ? error.body?.details : undefined);

  /** Shows the places a refusal names; false when it names none. */
  function show(error: unknown, sent: readonly PipelineFile[]): boolean {
    const found = [...problemsOf(details(error)), ...fieldProblems(details(error), sent)];
    if (found.length === 0) return false;
    problems = found;
    below = true;
    const here = found.find((x) => x.file === active && x.line !== undefined);
    if (here) ed?.mark(here.line ?? null, here.column);
    return true;
  }

  const fetchVersion = (of: Pipeline) => client.fetchQuery(versionQuery(ws, of.id, of.current_version));

  /** Saves the files as they are now. True when the server has them. */
  async function save(): Promise<boolean> {
    if (saving || readOnly) return false;
    if (!dirty) return true;
    saving = true;
    saveError = undefined;
    problems = [];
    said = "";
    const sent = draft;
    const send = (on: Pipeline) => patchPipeline(ws, on, { files: sent.map((f) => ({ ...f })) });
    try {
      let made: Pipeline;
      try {
        made = await send(base);
      } catch (error) {
        if (!(error instanceof ApiError) || error.status !== 412) throw error;
        const fresh = await client.fetchQuery({ ...pipelineQuery(ws, base.id), staleTime: 0 });
        if (fresh.current_version !== base.current_version) {
          const theirs = (await fetchVersion(fresh)).files ?? [];
          if (!sameFiles(theirs, saved)) {
            conflict = { pipeline: fresh, files: theirs };
            return false;
          }
        }
        // The files are still the ones this text started from: only the name or the description changed, or a deploy
        // made a new version of the same files.
        base = fresh;
        made = await send(fresh);
      }
      base = made;
      saved = sent;
      conflict = undefined;
      client.setQueryData(pipelineQuery(ws, made.id).queryKey, made);
      void client.invalidateQueries({ queryKey: [...pipelinesKey(ws), "list"], refetchType: "none" });
      void client.invalidateQueries({ queryKey: [...pipelinesKey(ws), made.id, "versions"], refetchType: "none" });
      said = m.savedAs({ number: String(made.current_version) });
      // The server writes the storage folder into a project file that names none.
      const project = sent.find((f) => f.path === PROJECT_FILE);
      if (!project || yamlLine(project.content, "storage") === undefined) await takeServerFiles(made, sent);
      return true;
    } catch (error) {
      if (!show(error, sent)) saveError = error;
      return false;
    } finally {
      saving = false;
    }
  }

  /** Takes the files as the server keeps them, unless the person typed on meanwhile. */
  async function takeServerFiles(made: Pipeline, sent: readonly PipelineFile[]): Promise<void> {
    const kept = await fetchVersion(made).catch(() => undefined);
    if (!kept?.files) return;
    saved = kept.files;
    if (draft !== sent) return;
    draft = kept.files;
    epoch += 1;
  }

  function keepMine(): void {
    if (!conflict) return;
    base = conflict.pipeline;
    saved = conflict.files;
    conflict = undefined;
  }

  /** Saves what is unsaved, then has the server check that version. */
  async function check(): Promise<PipelinePlan | undefined> {
    if (busy || !(await save())) return undefined;
    const control = new AbortController();
    checker = control;
    checkError = undefined;
    problems = [];
    said = "";
    const sent = saved;
    try {
      plan = await checkPipeline(ws, base.id, control.signal);
      void client.invalidateQueries({ queryKey: [...pipelinesKey(ws), base.id, "plan"], refetchType: "none" });
      said = m.checkClean();
      return plan;
    } catch (error) {
      if (control.signal.aborted) said = m.checkStopped();
      else if (!show(error, sent)) checkError = error;
      return undefined;
    } finally {
      checker = undefined;
    }
  }

  /** Follows the version a deploy made of the files this text started from. A failure is left to the next save. */
  async function follow(): Promise<void> {
    const was = base;
    try {
      const fresh = await client.fetchQuery({ ...pipelineQuery(ws, was.id), staleTime: 0 });
      if (fresh.current_version !== was.current_version) {
        if (!sameFiles((await fetchVersion(fresh)).files ?? [], saved)) return;
      }
      if (base === was && !saving) base = fresh;
    } catch {
      // The next save reads the pipeline again.
    }
  }

  /** "Your change" stands in place of the files, with an address of its own, so the browser's Back leads to them.
   * An address opened anew shows the files until the change is asked for. */
  let asked = $state(false);
  const changing = $derived(asked && plan !== undefined && page.url.searchParams.has("change"));
  $effect(() => onchanging(changing));
  let pushed = false;
  function turn(change: boolean, replaceState: boolean): void {
    const query = [...page.url.searchParams].filter(([name]) => name !== "change");
    if (change) query.push(["change", "1"]);
    const to = `?${new URLSearchParams(query).toString()}`;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- this page's own address, with another query
    void goto(query.length > 0 ? to : page.url.pathname, { replaceState });
  }
  async function review(): Promise<void> {
    if (!(await check())) return;
    asked = true;
    if (page.url.searchParams.has("change")) return;
    pushed = true;
    turn(true, false);
  }
  function backToFiles(): void {
    if (pushed) history.back();
    else turn(false, true);
  }
  /** Checks again for the change that is shown; what a failed check says is on the page of the files. */
  async function recheck(): Promise<void> {
    if (!(await check())) backToFiles();
  }

  // ---- Datasets ----------------------------------------------------------------------------------------------------

  let graph = $state(false);
  let picked = $state<string>();
  let outline: Outline | undefined = $state();
  const members = $derived(plan ? membersOf(plan) : []);
  const drawn = $derived(
    graphOf(members, ({ dataset: d }) => ({
      under: !d ? m.outside() : d.change === "unchanged" ? kindText(d.kind) : changeText(d.change),
    })),
  );
  const graphShown = $derived(graph && members.length > 0);
  const stale = $derived(plan !== undefined && (dirty || plan.version !== base.current_version));

  /** Opens a card's dataset beside the graph. Where the datasets were closed, the focus goes there, and back at the end. */
  async function pick(name: string): Promise<void> {
    const closed = outlinePane?.getClientRects().length === 0;
    if (closed) {
      opener = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
      side = "outline";
    }
    await tick();
    await outline?.reveal(name, closed);
  }

  // ---- Panes and leaving -------------------------------------------------------------------------------------------

  let filesPane: HTMLElement | undefined = $state();
  let outlinePane: HTMLElement | undefined = $state();
  let problemsPane: HTMLElement | undefined = $state();
  let problemsButton: HTMLElement | undefined = $state();
  async function toggle(what: "files" | "outline", from: HTMLElement | undefined): Promise<void> {
    if (side === what) return shut();
    side = what;
    opener = from;
    await tick();
    (what === "files" ? filesPane : outlinePane)?.focus();
  }
  function shut(): void {
    side = "none";
    opener?.focus();
    opener = undefined;
  }
  /** Closes the problems of a phone; the focus goes back to their button if it was in them. */
  function shutProblems(): void {
    const inside = problemsPane?.contains(document.activeElement);
    below = false;
    if (inside) problemsButton?.focus();
  }

  function key(event: KeyboardEvent): void {
    if (changing || away) return;
    if ((event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "s") {
      event.preventDefault();
      if (document.querySelector("dialog[open]")) return;
      if (readOnly) said = m.readOnly();
      else void save();
    } else if (event.key === "Escape" && !event.defaultPrevented && !document.querySelector("dialog[open]")) {
      if (side !== "none") shut();
      else shutProblems();
    }
  }

  // Of what is not in the page's own box only the question on leaving stays: unsaved text is there to be lost.
  $effect(() => {
    if (away) nameOpen = deleting = false;
  });

  let asking = $state(false);
  let target: URL | null = null;
  let passing = false;
  beforeNavigate(({ willUnload, cancel, to }) => {
    // After a sign-out the browser must not ask either: the page would stay for whoever is next.
    if (passing || !dirty || leavesSession(to)) return;
    // Between the files and the change of this pipeline nothing is lost.
    if (!willUnload && to?.url.pathname === page.url.pathname) return;
    cancel();
    if (willUnload || !to) return;
    target = to.url;
    asking = true;
  });
  function leave(): void {
    asking = false;
    if (!target) return;
    passing = true;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move the person started, let through
    void goto(target);
  }

  const back = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: base.id }));
</script>

<svelte:window onkeydown={key} />

<div class="k-page k-page--full pe" hidden={changing || away} data-side={side} data-below={below ? "" : undefined}>
  <div class="head">
    <PageHead title={base.name} back={{ href: back, label: m.backToPipeline() }}>
      {#snippet badge()}
        <span class="k-badge">
          {readOnly ? m.readOnly() : dirty ? m.unsaved() : m.version({ number: String(base.current_version) })}
        </span>
      {/snippet}
      {#snippet actions()}
        {#if !readOnly}
          <button class="k-btn" disabled={!dirty || busy} aria-keyshortcuts="Control+S" onclick={() => void save()}>
            {saving ? m.saving() : m.save()}
          </button>
          <button class="k-btn k-btn--primary" disabled={busy} onclick={() => void review()}>{c.see()}</button>
        {/if}
        <MoreMenu name={base.name}>
          {#snippet items(done: () => void)}
            <a
              role="menuitem"
              href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: base.id })}
              onclick={done}
            >
              {m.versions()}
            </a>
            <button
              role="menuitem"
              class="phone"
              onclick={() => {
                done();
                // The menu has given the focus back to its button.
                void toggle(
                  "outline",
                  document.activeElement instanceof HTMLElement ? document.activeElement : undefined,
                );
              }}
            >
              {m.datasets()}
            </button>
            {#if !readOnly && file && active !== PROJECT_FILE}
              <button
                role="menuitem"
                onclick={() => {
                  done();
                  name("rename");
                }}
              >
                {m.renameFile()}
              </button>
              <button
                role="menuitem"
                class="danger"
                onclick={() => {
                  done();
                  deleting = true;
                }}
              >
                {m.deleteFile()}
              </button>
            {/if}
          {/snippet}
        </MoreMenu>
      {/snippet}
    </PageHead>
    {#if base.deleted_at}<p>{m.readOnlyDeleted()}</p>
    {:else if readOnly}
      <p>
        {m.readOnlyManaged()} <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{p.managedLink()}</a>
        <code>{managedBy(base)}</code>
      </p>
    {/if}
    {#if from && dirty}<p>{m.fromVersion({ number: String(from.number) })}</p>{/if}
    {#if conflict}
      <div class="bar" role="alert">
        <div>
          <strong>{m.conflictTitle({ number: String(conflict.pipeline.current_version) })}</strong>
          <p>{m.conflictBody()}</p>
        </div>
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the resolved pipeline page with its version -->
        <a class="k-btn" href="{back}?version={conflict.pipeline.current_version}" target="_blank" rel="noopener">
          {m.conflictSee({ number: String(conflict.pipeline.current_version) })}
        </a>
        <button class="k-btn" onclick={keepMine}>{m.conflictKeep()}</button>
      </div>
    {/if}
    {#if saveError}<ErrorState error={saveError} title={m.saveFailedTitle()} onRetry={() => void save()} />{/if}
    {#if checkError}<ErrorState error={checkError} title={m.checkFailedTitle()} onRetry={() => void check()} />{/if}
    <div class="tools">
      <button
        class="k-btn k-btn--sm t-files"
        aria-expanded={side === "files"}
        aria-controls="{uid}-files"
        onclick={(e) => void toggle("files", e.currentTarget)}
      >
        {m.files()}
      </button>
      <button
        class="k-btn k-btn--sm t-outline"
        aria-expanded={side === "outline"}
        aria-controls="{uid}-outline"
        onclick={(e) => void toggle("outline", e.currentTarget)}
      >
        {m.datasets()}
      </button>
      <button
        class="k-btn k-btn--sm t-problems"
        aria-expanded={below}
        aria-controls="{uid}-problems"
        bind:this={problemsButton}
        onclick={() => (below = !below)}
      >
        {m.problemsCount({ count: problems.length })}
      </button>
      {#if members.length > 0}
        <button class="k-btn k-btn--sm" aria-pressed={graphShown} onclick={() => (graph = !graph)}>
          {m.datasetGraph()}
        </button>
      {/if}
      {#if checking}
        <button class="k-btn k-btn--sm" onclick={() => checker?.abort()}>{m.cancelCheck()}</button>
      {:else if !readOnly}
        <button class="k-btn k-btn--sm" disabled={busy} onclick={() => void check()}>
          {dirty ? m.saveAndCheck() : m.check()}
        </button>
      {/if}
      <span role="status">{checking ? m.checking() : saving ? m.saving() : said}</span>
    </div>
  </div>

  <section id="{uid}-files" class="pane files" bind:this={filesPane} tabindex="-1" aria-labelledby="{uid}-files-h">
    <div class="pane-head">
      <h2 id="{uid}-files-h">{m.files()}</h2>
      {#if !readOnly}
        <button class="k-btn k-btn--sm" onclick={() => name("new")}><Icon name="plus" small /> {m.newFile()}</button>
      {/if}
      <button class="k-btn k-btn--icon shut" aria-label={m.filesClose()} onclick={shut}><Icon name="x" small /></button>
    </div>
    <FileTree {paths} {active} {changed} onOpen={(x) => void open(x)} />
  </section>

  {#if graphShown}
    <div class="flow">
      {#if stale}<p class="hint">{m.datasetsStale()}</p>{/if}
      {#await import("#lib/ui/flow/Graph.svelte") then { default: Graph }}
        <Graph
          {...drawn}
          label={m.graphOf({ name: base.name })}
          nodeHead={m.dataset()}
          beforeHead={m.reads()}
          afterHead={m.readBy()}
          selected={picked}
          onselect={(name) => void pick(name)}
        />
      {:catch error}
        <ErrorState {error} />
      {/await}
    </div>
  {/if}
  <!-- Under the graph the open file stays as it is, with its place and its undo steps. -->
  <div class="mid" class:away={graphShown}>
    <FileTabs {tabs} {active} {changed} panel="{uid}-panel" onOpen={(x) => void open(x)} onClose={close} />
    {#if file}
      <div id="{uid}-panel" class="text" role="tabpanel" aria-labelledby="{uid}-panel-tab-{tabs.indexOf(active)}">
        {#key `${epoch} ${active}`}
          <SqlEditor
            bind:this={ed}
            initial={file.content}
            label={m.fileLabel({ path: active })}
            {readOnly}
            plain={!active.endsWith(".sql")}
            onRun={() => void check()}
            onChange={edit}
          />
        {/key}
      </div>
      {#if markedLines.length > 0}
        <ul class="marked">
          {#each markedLines as x, i (i)}<li>{m.problemAtLine({ line: String(x.line), message: x.message })}</li>{/each}
        </ul>
      {/if}
    {:else}
      <p class="none">{m.noFileOpen()}</p>
    {/if}
  </div>

  <section
    id="{uid}-outline"
    class="pane outline"
    bind:this={outlinePane}
    tabindex="-1"
    aria-labelledby="{uid}-outline-h"
  >
    <div class="pane-head">
      <h2 id="{uid}-outline-h">{m.datasets()}</h2>
      <button class="k-btn k-btn--icon shut" aria-label={m.datasetsClose()} onclick={shut}>
        <Icon name="x" small />
      </button>
    </div>
    {#if !plan}
      <p class="hint">{m.datasetsUnchecked()}</p>
    {:else}
      {#if stale}<p class="hint">{m.datasetsStale()}</p>{/if}
      {#if plan.datasets.length === 0}<p class="hint">{m.datasetsNone()}</p>{/if}
      <Outline {ws} {members} bind:this={outline} bind:selected={picked} />
    {/if}
  </section>

  <section id="{uid}-problems" class="problems" bind:this={problemsPane} aria-labelledby="{uid}-problems-h">
    <div class="pane-head">
      <h2 id="{uid}-problems-h">{m.problems()}</h2>
      <button class="k-btn k-btn--icon shut" aria-label={m.problemsClose()} onclick={shutProblems}>
        <Icon name="x" small />
      </button>
    </div>
    {#if problems.length === 0}
      <p class="hint">{plan && !dirty && !checking && !checkError ? m.checkClean() : m.problemsNone()}</p>
    {:else}
      <ul>
        {#each problems as x, i (i)}
          <li>
            {#if x.file && paths.includes(x.file)}
              <button
                onclick={() => {
                  below = false;
                  void open(x.file ?? "", x);
                }}
              >
                <span class="where">
                  {x.line !== undefined ? m.problemPlace({ file: x.file, line: String(x.line) }) : x.file}
                </span>
                {x.message}
              </button>
            {:else}
              <div>
                {#if x.dataset}<code class="where">{x.dataset}</code>{/if}
                {x.message}
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  </section>
</div>

<FormDialog
  bind:open={nameOpen}
  title={naming === "new" ? m.newFile() : m.renameFile()}
  action={naming === "new" ? m.createFile() : m.rename()}
  onsubmit={named}
>
  <Field
    label={m.filePath()}
    id="{uid}-path"
    hint={m.filePathHint()}
    error={tried && full ? m.tooManyFiles({ count: MAX_FILES }) : tried && pathWrong ? pathText(pathWrong) : undefined}
  >
    {#snippet control(at)}
      <input {...at} class="k-input" autocomplete="off" spellcheck="false" bind:value={path} />
    {/snippet}
  </Field>
</FormDialog>

<Confirm bind:open={deleting} title={m.deleteFile()} action={m.deleteFile()} danger onconfirm={removeFile}>
  <p>{m.deleteFileBody({ path: active })}</p>
</Confirm>

<Confirm bind:open={asking} title={m.leaveTitle()} action={m.leave()} dismiss={m.stay()} danger onconfirm={leave}>
  <p>{m.leaveBody()}</p>
</Confirm>

{#if asked && plan}
  {#await import("./Change.svelte") then { default: Change }}
    <Change
      {ws}
      pipeline={base}
      {plan}
      {checking}
      owner={principalInside(base.run_as, me)}
      shown={changing && !away}
      onback={backToFiles}
      onrecheck={() => void recheck()}
      onended={() => void follow()}
    />
  {:catch error}
    {#if !away}<div class="k-page"><ErrorState {error} onRetry={() => location.reload()} /></div>{/if}
  {/await}
{/if}

<style>
  .pe[hidden] {
    display: none;
  }
  .pe {
    display: grid;
    grid-template: "head" auto "mid" minmax(260px, 1fr) "problems" auto / minmax(0, 1fr);
    min-height: calc(100dvh - var(--topbar-h) - var(--bar-b));
  }
  .head {
    grid-area: head;
    display: grid;
    gap: var(--space-3);
    min-width: 0;
    padding: var(--space-4) var(--space-4) var(--space-3);
    border-bottom: 1px solid var(--border);
  }
  .tools,
  .bar {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    align-items: center;
  }
  .bar {
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
  }
  .bar > div {
    flex: 1 1 280px;
  }
  .mid {
    grid-area: mid;
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .tools [aria-pressed="true"] {
    border-color: var(--sel-edge);
    background: var(--sel-bg);
  }
  .mid.away {
    display: none;
  }
  .flow {
    grid-area: mid;
    min-width: 0;
    padding: var(--space-3) var(--space-4);
    overflow: auto;
  }
  .text {
    flex: 1;
    min-height: 0;
  }
  .text :global(.sqlx-ed) {
    height: 100%;
    min-height: 260px;
    border-bottom: 0;
  }
  .none,
  .hint {
    color: var(--muted);
  }
  .none {
    padding: var(--space-6);
  }
  .marked {
    margin: 0;
    padding: var(--space-2) var(--space-4);
    border-top: 1px solid var(--border);
    background: var(--err-bg);
    color: var(--err);
    list-style: none;
    overflow-wrap: anywhere;
  }
  .pane,
  .problems {
    min-width: 0;
    padding: var(--space-3) var(--space-4);
    background: var(--bg);
    overflow: auto;
  }
  .pane:focus {
    outline: none;
  }
  .problems {
    grid-area: problems;
    max-height: 34dvh;
    border-top: 1px solid var(--border);
  }
  .pane-head {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    align-items: center;
    min-height: 32px;
  }
  .pane-head h2 {
    flex: 1;
    font: var(--t-section);
  }
  .problems ul {
    margin: var(--space-2) 0 0;
    padding: 0;
    list-style: none;
  }
  .problems li > * {
    display: block;
    width: 100%;
    padding: 6px 8px;
    border: 0;
    background: none;
    color: var(--text);
    font: inherit;
    text-align: left;
    overflow-wrap: anywhere;
  }
  .problems li > button {
    border-radius: var(--radius-md);
    cursor: pointer;
  }
  .problems li > button:hover {
    background: var(--surface-2);
  }
  .problems li > button:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: -2px;
  }
  .where {
    display: block;
    color: var(--err);
    font-weight: 600;
  }

  /* Under 1024 px the side panes are drawers, one at a time. */
  @media (max-width: 1023px) {
    .pane {
      display: none;
      position: fixed;
      z-index: var(--z-drawer);
      top: var(--topbar-h);
      bottom: 0;
      left: 0;
      width: min(340px, 100%);
      border-right: 1px solid var(--border);
      box-shadow: var(--shadow-pop);
    }
    .outline {
      right: 0;
      left: auto;
      border-right: 0;
      border-left: 1px solid var(--border);
    }
    [data-side="files"] .files,
    [data-side="outline"] .outline {
      display: block;
    }
  }
  @media (max-width: 767px) {
    .t-outline {
      display: none;
    }
    .problems {
      display: none;
      position: fixed;
      z-index: var(--z-drawer);
      right: 0;
      bottom: 0;
      left: 0;
      max-height: 60dvh;
      box-shadow: var(--shadow-pop);
    }
    [data-below] .problems {
      display: block;
    }
  }
  @media (min-width: 768px) {
    .t-problems,
    .phone,
    .problems .shut {
      display: none;
    }
  }
  @media (min-width: 1024px) {
    .pe {
      grid-template:
        "head head" auto
        "side mid" minmax(260px, 1fr)
        "side problems" auto / 260px minmax(0, 1fr);
    }
    .t-files,
    .files .shut {
      display: none;
    }
    .pane {
      grid-area: side;
      border-right: 1px solid var(--border);
    }
    .outline,
    [data-side="outline"] .files {
      display: none;
    }
    [data-side="outline"] .outline {
      display: block;
    }
  }
  @media (min-width: 1280px) {
    [data-side="outline"] .files {
      display: block;
    }
    .outline {
      grid-area: outline;
      border-right: 0;
      border-left: 1px solid var(--border);
    }
    .pe[data-side="outline"] {
      grid-template:
        "head head head" auto
        "side mid outline" minmax(260px, 1fr)
        "side problems outline" auto / 260px minmax(0, 1fr) 300px;
    }
  }
  @media (min-width: 1600px) {
    .pe,
    .pe[data-side="outline"] {
      grid-template:
        "head head head" auto
        "side mid outline" minmax(260px, 1fr)
        "side problems outline" auto / 280px minmax(0, 1fr) 320px;
    }
    .outline {
      display: block;
    }
    .t-outline,
    .outline .shut {
      display: none;
    }
  }
</style>
