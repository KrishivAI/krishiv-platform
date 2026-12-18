<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Git panel of a notebook in a working copy: the branch and how far it is from the remote, the changes as of the
     last check, pull, commit, push, switch or create a branch, discard, and after a pull that met the person's own
     changes the conflicts. One operation runs at a time: the buttons stay usable, and a press meanwhile says so.
     What the remote or Git answers is shown as text only. -->
<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import {
    findCopy,
    followOperation,
    operationProblem,
    OUTCOME_UNKNOWN,
    problemOf,
    problemText,
    readCopy,
    readSides,
    resolveConflict,
    running,
    startOperation,
    type GitAction,
    type GitConflict,
    type GitCopy,
    type GitOperation,
    type GitProblem,
    type SideView,
  } from "#lib/notebooks/git.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    folder,
    inRepo,
    beforeRun,
    onChanged,
    alive,
    onClose,
  }: {
    ws: string;
    folder: string;
    /** The notebook's path in the repository. */
    inRepo: string;
    /** Writes the page's edits; false when they could not be written. */
    beforeRun: () => Promise<boolean>;
    /** Files may have changed: the page reads its notebook again; false when the file is gone. */
    onChanged: () => Promise<boolean>;
    /** Whether the page is still open; an operation is followed until then, also with the panel closed. */
    alive: () => boolean;
    onClose: () => void;
  } = $props();

  /** Files listed under a problem before "and N more". */
  const SHOWN_PATHS = 20;

  let copy = $state<GitCopy>();
  let loading = $state(true);
  let error = $state<unknown>();
  /** What runs now: an operation's kind, or `resolve`. */
  let busy = $state<string>();
  let done = $state("");
  let problem = $state<GitProblem>();
  /** Something the person has to do first, said by the page itself. */
  let hint = $state<string>();
  let missing = $state(false);

  let chosen = $state<string[]>([]);
  /** The person ticked something: the page no longer chooses the open notebook for them. */
  let touched = $state(false);
  let message = $state("");
  let switching = $state(false);
  let branch = $state("");
  let create = $state(false);
  let discardOpen = $state(false);
  let abortOpen = $state(false);
  let both = $state<{ path: string; views?: { mine: SideView; theirs: SideView }; failed?: boolean }>();

  let panel = $state<HTMLElement>();
  let messageBox = $state<HTMLTextAreaElement>();
  let branchBox = $state<HTMLInputElement>();

  /** Any other state, also one this console does not know, still has to be settled. */
  const settled = (state: string) => state === "mine" || state === "theirs" || state === "edited";
  const unsettled = $derived(copy ? copy.conflicts.filter((c) => !settled(c.state)).map((c) => c.path) : []);
  const told = $derived(problem ? problemText(problem) : undefined);
  const allChosen = $derived(!!copy && copy.changes.length > 0 && chosen.length === copy.changes.length);

  function show(c: GitCopy): void {
    copy = c;
    const listed = c.changes.map((x) => x.path);
    chosen = chosen.filter((p) => listed.includes(p));
    if (!touched && chosen.length === 0 && listed.includes(inRepo)) chosen = [inRepo];
    if (both && !c.conflicts.some((x) => x.path === both?.path)) both = undefined;
  }

  async function load(): Promise<void> {
    loading = true;
    error = undefined;
    try {
      const c = await findCopy(ws, folder);
      if (c) {
        show(c);
        // Started before the panel was open, or in another tab.
        if (c.operation && running(c.operation)) void attend(c.id, c.operation);
        // The list is as the last check left it, or empty before the first one.
        else void refresh();
      } else copy = undefined;
    } catch (e) {
      error = e;
    } finally {
      loading = false;
    }
  }
  onMount(() => void load());

  /** Follows an operation to its end; true when it is done, undefined when nobody waits for it any more. */
  async function follow(w: string, id: string, op: GitOperation): Promise<boolean | undefined> {
    let ended: GitOperation | undefined;
    try {
      ended = await followOperation(w, id, op, alive);
    } catch {
      problem = { code: OUTCOME_UNKNOWN, message: "", paths: [], recovered: [] };
      return false;
    }
    if (!ended) return undefined;
    const failed = operationProblem(ended);
    if (failed) problem = failed;
    return failed === undefined;
  }

  /** Reads the copy and the notebook as the operation left them. */
  async function settle(w: string, id: string): Promise<void> {
    try {
      show(await readCopy(w, id));
    } catch {
      // The copy as last read stands; "Refresh" reads it again.
    }
    missing = !(await onChanged());
  }

  /** Follows an operation this panel did not start. */
  async function attend(id: string, op: GitOperation): Promise<void> {
    busy = op.kind;
    const ended = await follow(ws, id, op);
    if (ended !== undefined) await settle(ws, id);
    busy = undefined;
  }

  /**
   * Runs one operation (or settles a file, which answers at once): the page's edits are written first, and the copy
   * and the notebook are read again whatever the outcome. `after` is called when it is done.
   */
  async function run(
    kind: string,
    start: (w: string, id: string) => Promise<GitOperation | void>,
    after: (c: GitCopy) => void,
  ): Promise<void> {
    if (!copy) return;
    const [w, id] = [ws, copy.id];
    hint = undefined;
    done = "";
    if (busy !== undefined) {
      problem = { code: "KRISHIV_GIT_OPERATION_RUNNING", message: "", paths: [], recovered: [] };
      return;
    }
    problem = undefined;
    busy = kind;
    let other: GitOperation | undefined;
    try {
      const saved = await beforeRun();
      // A push and a check leave the files alone; anything else would miss or overwrite the edits.
      if (!saved && kind !== "push" && kind !== "status") {
        hint = m.gitUnsaved();
        return;
      }
      let ok: boolean | undefined;
      try {
        const op = await start(w, id);
        ok = op ? await follow(w, id, op) : true;
      } catch (e) {
        problem = problemOf(e);
        ok = false;
      }
      if (ok === undefined) return;
      await settle(w, id);
      if (ok && copy) after(copy);
      if (!ok && copy?.operation && running(copy.operation)) other = copy.operation;
    } finally {
      busy = undefined;
      if (other) void attend(id, other);
      // A check was asked for by opening the panel, or by a button that stays: the focus is where the person left it.
      if (kind !== "status") void keepFocus();
    }
  }

  /** The pressed button may be gone now (a merge began or ended): the focus goes to the panel's heading. */
  async function keepFocus(): Promise<void> {
    await tick();
    const at = document.activeElement;
    if (at && at !== document.body && !(at instanceof HTMLButtonElement && at.disabled)) return;
    panel?.querySelector<HTMLElement>("h2")?.focus();
  }

  const act = (a: GitAction, after: (c: GitCopy) => void) => run(a.kind, (w, id) => startOperation(w, id, a), after);

  const refresh = () => act({ kind: "status" }, () => {});
  const pull = () =>
    act({ kind: "pull" }, (c) => (done = c.conflicts.length > 0 ? m.gitDonePullConflicts() : m.gitDonePull()));
  const push = () => act({ kind: "push" }, () => (done = m.gitDonePush()));

  function say(text: string, field?: HTMLElement): void {
    problem = undefined;
    done = "";
    hint = text;
    field?.focus();
  }

  function commit(): void {
    if (!copy) return;
    if (unsettled.length > 0) {
      hint = undefined;
      done = "";
      problem = { code: "KRISHIV_GIT_CONFLICTS", message: "", paths: unsettled, recovered: [] };
      return;
    }
    const text = message.trim();
    if (!copy.merging && chosen.length === 0) return say(m.gitNeedPaths());
    if (!text) return say(m.gitNeedMessage(), messageBox);
    // A merge is committed whole, so it names no files.
    void act({ kind: "commit", message: text, paths: copy.merging ? [] : [...chosen] }, () => {
      message = "";
      touched = false;
      done = m.gitDoneCommit();
    });
  }

  function checkout(): void {
    const name = branch.trim();
    if (!name) return say(m.gitNeedBranch(), branchBox);
    void act({ kind: "checkout", branch: name, create }, (c) => {
      switching = false;
      branch = "";
      create = false;
      done = m.gitDoneCheckout({ branch: c.branch });
    });
  }

  function askDiscard(): void {
    if (chosen.length === 0) return say(m.gitNeedPaths());
    discardOpen = true;
  }

  function discard(): void {
    discardOpen = false;
    void act({ kind: "discard", paths: [...chosen] }, () => {
      touched = false;
      done = m.gitDoneDiscard();
    });
  }

  function abort(): void {
    abortOpen = false;
    void act({ kind: "abort_merge" }, () => (done = m.gitDoneAbort()));
  }

  const take = (c: GitConflict, side: "mine" | "theirs" | "edited") =>
    run(
      "resolve",
      (w, id) => resolveConflict(w, id, c.path, side),
      () => {},
    );

  async function openBoth(c: GitConflict): Promise<void> {
    if (!copy) return;
    if (both?.path === c.path) {
      both = undefined;
      return;
    }
    both = { path: c.path };
    const mark = untrack(() => both);
    let next: typeof both;
    try {
      next = { path: c.path, views: await readSides(ws, copy.id, c) };
    } catch {
      next = { path: c.path, failed: true };
    }
    // Another file was opened, or this one closed, meanwhile.
    if (both === mark) both = next;
  }

  function choose(path: string, on: boolean): void {
    touched = true;
    chosen = on ? [...chosen, path] : chosen.filter((p) => p !== path);
  }

  const when = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }).format(
      new Date(iso),
    );
  const changeText = (c: string) =>
    c === "added" ? m.gitAdded() : c === "deleted" ? m.gitDeleted() : c === "changed" ? m.gitChanged() : c;
  const settledText = (s: string) =>
    s === "mine"
      ? m.gitTookMine()
      : s === "theirs"
        ? m.gitTookTheirs()
        : s === "edited"
          ? m.gitTookEdited()
          : m.gitUnsettled();
  function busyText(kind: string): string {
    if (kind === "status") return m.gitRunStatus();
    if (kind === "pull") return m.gitRunPull();
    if (kind === "commit") return m.gitRunCommit();
    if (kind === "push") return m.gitRunPush();
    if (kind === "checkout") return m.gitRunCheckout();
    if (kind === "discard") return m.gitRunDiscard();
    if (kind === "abort_merge") return m.gitRunAbort();
    if (kind === "resolve") return m.gitRunResolve();
    return m.gitRunOther();
  }
</script>

{#snippet side(name: string, v: SideView)}
  <section class="nb-git-side">
    <h4>{name}</h4>
    {#if v.kind === "text"}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre tabindex="0" role="region" aria-label={name}>{v.text}</pre>
    {:else}
      <p class="nb-quiet">
        {v.kind === "absent" ? m.gitSideAbsent() : v.kind === "large" ? m.gitSideLarge() : m.gitSideBinary()}
      </p>
    {/if}
  </section>
{/snippet}

<section class="k-panel nb-git" aria-labelledby="nb-git-h" bind:this={panel}>
  <div class="k-panel-head">
    <h2 id="nb-git-h" tabindex="-1">{m.gitTitle()}</h2>
    <button type="button" class="k-btn k-btn--ghost k-btn--sm" aria-label={m.gitClose()} onclick={onClose}>
      <Icon name="x" small />
    </button>
  </div>
  <div class="k-panel-body stack">
    {#if loading}
      <Loading lines={3} />
    {:else if error !== undefined}
      <ErrorState read title={m.gitReadFailed()} {error} onRetry={() => void load()} />
    {:else if !copy}
      <p class="nb-quiet">{m.gitNoCopy()}</p>
    {:else}
      <div>
        <p class="nb-git-branch">
          <strong>{m.gitBranch({ branch: copy.branch })}</strong>
          {#if copy.ahead === undefined}
            <span class="nb-quiet">{m.gitNoRemoteBranch()}</span>
          {:else}
            {#if copy.ahead > 0}<span class="k-badge k-badge--nodot">{m.gitAhead({ count: copy.ahead })}</span>{/if}
            {#if copy.behind}<span class="k-badge k-badge--nodot">{m.gitBehind({ count: copy.behind })}</span>{/if}
            {#if copy.ahead === 0 && !copy.behind}<span class="nb-quiet">{m.gitUpToDate()}</span>{/if}
          {/if}
        </p>
        <p class="nb-quiet nb-git-url">{copy.repo_url}</p>
      </div>
      <div class="nb-git-acts">
        {#if !copy.merging}
          <button type="button" class="k-btn k-btn--sm" onclick={() => void pull()}>{m.gitPull()}</button>
        {/if}
        <button type="button" class="k-btn k-btn--sm" disabled={copy.ahead === 0} onclick={() => void push()}>
          {m.gitPush()}
        </button>
        {#if !copy.merging}
          <button
            type="button"
            class="k-btn k-btn--sm"
            aria-expanded={switching}
            onclick={async () => {
              switching = !switching;
              await tick();
              if (switching) branchBox?.focus();
            }}
          >
            {m.gitSwitch()}
          </button>
        {/if}
      </div>

      {#if switching && !copy.merging}
        <form
          class="nb-git-switch"
          onsubmit={(e) => {
            e.preventDefault();
            checkout();
          }}
        >
          <div class="k-field">
            <label for="nb-git-branch">{m.gitBranchName()}</label>
            <input
              id="nb-git-branch"
              class="k-input mono"
              bind:this={branchBox}
              bind:value={branch}
              autocomplete="off"
              autocapitalize="off"
              spellcheck="false"
            />
          </div>
          <label class="k-check"><input type="checkbox" bind:checked={create} />{m.gitCreate()}</label>
          <div class="nb-git-acts">
            <button class="k-btn k-btn--sm k-btn--primary">{create ? m.gitCreateGo() : m.gitSwitchGo()}</button>
            <button type="button" class="k-btn k-btn--sm" onclick={() => (switching = false)}>{m.gitCancel()}</button>
          </div>
        </form>
      {/if}

      <p class="nb-git-state" role="status">{busy === undefined ? done : busyText(busy)}</p>
      {#if told && problem}
        <div class="k-callout k-callout--warn" role="alert">
          <Icon name="warn" />
          <div>
            <p>{told.text}</p>
            {#if told.reason}<p class="nb-git-reason">{told.reason}</p>{/if}
            {#if problem.paths.length > 0}
              <ul class="nb-git-paths" aria-label={m.gitPaths()}>
                {#each problem.paths.slice(0, SHOWN_PATHS) as p, i (i)}<li>{p}</li>{/each}
                {#if problem.paths.length > SHOWN_PATHS}
                  <li>{m.gitMorePaths({ count: problem.paths.length - SHOWN_PATHS })}</li>
                {/if}
              </ul>
            {/if}
            {#if problem.recovered.length > 0}
              <ul class="nb-git-paths" aria-label={m.gitPaths()}>
                {#each problem.recovered.slice(0, SHOWN_PATHS) as r, i (i)}
                  <li>{m.gitRecovered({ path: r.path, kept: r.recovered_path })}</li>
                {/each}
                {#if problem.recovered.length > SHOWN_PATHS}
                  <li>{m.gitMorePaths({ count: problem.recovered.length - SHOWN_PATHS })}</li>
                {/if}
              </ul>
            {/if}
          </div>
        </div>
      {:else if hint}
        <p class="k-callout k-callout--warn" role="alert"><Icon name="warn" /><span>{hint}</span></p>
      {/if}
      {#if missing}
        <p class="k-callout k-callout--warn" role="alert"><Icon name="warn" /><span>{m.gitNotebookGone()}</span></p>
      {/if}

      {#if copy.merging}
        <section class="stack" aria-labelledby="nb-git-conflicts">
          <h3 id="nb-git-conflicts">{m.gitConflicts()}</h3>
          <p class="nb-quiet">{unsettled.length > 0 ? m.gitConflictsNote() : m.gitAllSettled()}</p>
          <ul class="nb-git-list">
            {#each copy.conflicts as c (c.path)}
              <li>
                <div class="nb-git-file">
                  <span class="mono">{c.path}</span>
                  <span class="k-badge {settled(c.state) ? 'k-badge--ok' : 'k-badge--warn'}">
                    {settledText(c.state)}
                  </span>
                </div>
                <div class="nb-git-acts">
                  <button
                    type="button"
                    class="k-btn k-btn--sm"
                    aria-expanded={both?.path === c.path}
                    aria-label={both?.path === c.path
                      ? m.gitCloseBothLabel({ path: c.path })
                      : m.gitOpenBothLabel({ path: c.path })}
                    onclick={() => void openBoth(c)}
                  >
                    {both?.path === c.path ? m.gitCloseBoth() : m.gitOpenBoth()}
                  </button>
                  <button
                    type="button"
                    class="k-btn k-btn--sm"
                    aria-label={m.gitKeepMineLabel({ path: c.path })}
                    onclick={() => void take(c, "mine")}
                  >
                    {m.gitKeepMine()}
                  </button>
                  <button
                    type="button"
                    class="k-btn k-btn--sm"
                    aria-label={m.gitTakeTheirsLabel({ path: c.path })}
                    onclick={() => void take(c, "theirs")}
                  >
                    {m.gitTakeTheirs()}
                  </button>
                  <button
                    type="button"
                    class="k-btn k-btn--sm"
                    aria-label={m.gitUseEditedLabel({ path: c.path })}
                    onclick={() => void take(c, "edited")}
                  >
                    {m.gitUseEdited()}
                  </button>
                </div>
                {#if both?.path === c.path}
                  {#if both.views}
                    <div class="nb-git-sides">
                      {@render side(m.gitMine(), both.views.mine)}
                      {@render side(m.gitTheirs(), both.views.theirs)}
                    </div>
                  {:else if both.failed}
                    <p role="alert">{m.gitSidesFailed()}</p>
                  {:else}
                    <Loading lines={3} />
                  {/if}
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      <section class="stack" aria-labelledby="nb-git-changes">
        <div class="nb-git-file">
          <h3 id="nb-git-changes">{m.gitChanges()}</h3>
          <span class="nb-quiet">
            {copy.status_at ? m.gitAsOf({ time: when(copy.status_at) }) : m.gitNeverChecked()}
          </span>
          <button type="button" class="k-btn k-btn--sm" onclick={() => void refresh()}>{m.gitRefresh()}</button>
        </div>
        {#if copy.changes.length === 0}
          {#if copy.status_at}<p class="nb-quiet">{m.gitNoChanges()}</p>{/if}
        {:else}
          {#if !copy.merging && copy.changes.length > 1}
            <label class="k-check">
              <input
                type="checkbox"
                checked={allChosen}
                onchange={(e) => {
                  touched = true;
                  chosen = e.currentTarget.checked && copy ? copy.changes.map((c) => c.path) : [];
                }}
              />{m.gitAll()}
            </label>
          {/if}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="nb-git-changes" tabindex="0" role="region" aria-labelledby="nb-git-changes">
            <ul class="nb-git-list">
              {#each copy.changes as c (c.path)}
                <li class="nb-git-file">
                  {#if copy.merging}
                    <span class="mono">{c.path}</span>
                  {:else}
                    <label class="k-check">
                      <input
                        type="checkbox"
                        checked={chosen.includes(c.path)}
                        onchange={(e) => choose(c.path, e.currentTarget.checked)}
                      /><span class="mono">{c.path}</span>
                    </label>
                  {/if}
                  <span class="nb-quiet">{changeText(c.change)}</span>
                </li>
              {/each}
            </ul>
          </div>
          {#if copy.changes_total > copy.changes.length}
            <p class="nb-quiet">{m.gitChangesMore({ shown: copy.changes.length, total: copy.changes_total })}</p>
          {/if}
        {/if}
      </section>

      {#if copy.merging || copy.changes.length > 0}
        <form
          class="stack"
          onsubmit={(e) => {
            e.preventDefault();
            commit();
          }}
        >
          <div class="k-field">
            <label for="nb-git-message">{m.gitMessage()}</label>
            <textarea
              id="nb-git-message"
              class="k-textarea"
              rows="2"
              bind:this={messageBox}
              bind:value={message}
              aria-describedby="nb-git-outputs"></textarea>
          </div>
          <p class="nb-quiet" id="nb-git-outputs">{m.gitOutputsNote()}</p>
          <div class="nb-git-acts">
            <button class="k-btn k-btn--sm k-btn--primary">{copy.merging ? m.gitCommitMerge() : m.gitCommit()}</button>
            {#if copy.merging}
              <button type="button" class="k-btn k-btn--sm k-btn--danger" onclick={() => (abortOpen = true)}>
                {m.gitAbort()}
              </button>
            {:else}
              <button type="button" class="k-btn k-btn--sm k-btn--danger" onclick={askDiscard}>{m.gitDiscard()}</button>
            {/if}
          </div>
        </form>
      {/if}
      <p class="nb-quiet">{m.gitLimits()}</p>
    {/if}
  </div>
</section>

<Confirm
  bind:open={discardOpen}
  title={m.gitDiscardTitle({ count: chosen.length })}
  action={m.gitDiscard()}
  danger
  onconfirm={discard}
>
  <p>{m.gitDiscardBody()}</p>
</Confirm>
<Confirm bind:open={abortOpen} title={m.gitAbortTitle()} action={m.gitAbort()} danger onconfirm={abort}>
  <p>{m.gitAbortBody()}</p>
</Confirm>
