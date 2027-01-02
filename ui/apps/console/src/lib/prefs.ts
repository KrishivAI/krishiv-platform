// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The only module that touches browser storage (ESLint refuses it elsewhere). It holds layout state and nothing
// secret: the last workspace, the compute chosen in each workspace's picker, each person's open tabs of the SQL
// editor in each workspace (paths, never a query's text) and the jobs they made from the queries there (ids and times),
// the level last given in the Share dialog for each kind of object, the columns chosen in each table, the widths of the
// page's sections, which tabs edit a notebook (ids and times), the one-reload flag of a missing chunk, the workspaces whose setup page Home already opened since the
// last sign-in, and the ids of the statements dashboards ran here.
// Storage may be off (a private window, a policy), so every call survives an exception.

const LAST_WORKSPACE = "krishiv.lastWorkspace";
const CHUNK_RELOADED = "krishiv.chunkReloaded";
const COMPUTE = "krishiv.compute.";
const SQL_TABS = "krishiv.sqlTabs.";
const SQL_JOBS = "krishiv.sqlJobs.";
const SHARE_LEVEL = "krishiv.shareLevel.";
const COLUMNS = "krishiv.columns.";
const SECTIONS = "krishiv.sections";
const SETUP_SHOWN = "krishiv.setupShown";
const DASHBOARD_RUNS = "krishiv.dashboardRuns";
const EDIT_TABS = "krishiv.editTabs.";

function read(store: () => Storage, key: string): string | null {
  try {
    return store().getItem(key);
  } catch {
    return null;
  }
}

function write(store: () => Storage, key: string, value: string | null): void {
  try {
    if (value === null) store().removeItem(key);
    else store().setItem(key, value);
  } catch {
    // Storage off: the console works without it, it only forgets.
  }
}

const local = () => localStorage;
const session = () => sessionStorage;

/** The workspace the person used last, by name, so `/` and the way back open it again. */
export function lastWorkspace(): string | null {
  return read(local, LAST_WORKSPACE);
}

export function rememberWorkspace(name: string): void {
  write(local, LAST_WORKSPACE, name);
}

/** The widths of the sections beside a page, as stored (`frame/section-size.svelte.ts` writes and parses it). */
export function sectionWidths(): string | null {
  return read(local, SECTIONS);
}

export function rememberSectionWidths(stored: string): void {
  write(local, SECTIONS, stored);
}

/** The compute the person chose in the frame's picker for workspace `ws`, by name. */
export function chosenCompute(ws: string): string | null {
  return read(local, COMPUTE + ws);
}

export function rememberCompute(ws: string, name: string): void {
  write(local, COMPUTE + ws, name);
}

// Of each person their own, by id: a browser may be shared, and a query's name says what it is about.
/** The SQL editor's open tabs of `person` in workspace `ws` as stored (`sql/tabs.ts` writes and parses it); null when none are. */
export function sqlTabs(person: string, ws: string): string | null {
  return read(local, `${SQL_TABS}${person}.${ws}`);
}

export function rememberSqlTabs(person: string, ws: string, stored: string): void {
  write(local, `${SQL_TABS}${person}.${ws}`, stored);
}

/** The jobs `person` made here from the queries of workspace `ws` as stored (`sql/scheduled.ts` writes and parses it). */
export function sqlJobs(person: string, ws: string): string | null {
  return read(local, `${SQL_JOBS}${person}.${ws}`);
}

export function rememberSqlJobs(person: string, ws: string, stored: string): void {
  write(local, `${SQL_JOBS}${person}.${ws}`, stored);
}

/** The level the person last gave in the Share dialog on an object of `kind`. */
export function shareLevel(kind: string): string | null {
  return read(local, SHARE_LEVEL + kind);
}

export function rememberShareLevel(kind: string, level: string): void {
  write(local, SHARE_LEVEL + kind, level);
}

/** The columns the person chose in the table `table`, as stored (`ui/table.ts` parses it); null when none were. */
export function chosenColumns(table: string): string | null {
  return read(local, COLUMNS + table);
}

/** `null` forgets the choice. */
export function rememberColumns(table: string, stored: string | null): void {
  write(local, COLUMNS + table, stored);
}

/** The tab `tab` edits `file` since `at`, in milliseconds; `null` when it stops. */
export function rememberEditTab(file: string, tab: string, at: number | null): void {
  write(local, `${EDIT_TABS}${file}.${tab}`, at === null ? null : String(at));
}

/** The tabs of this browser that said they edit `file`, each with when it said so last. */
export function editTabs(file: string): [tab: string, at: number][] {
  const prefix = `${EDIT_TABS}${file}.`;
  try {
    return Object.keys(local())
      .filter((k) => k.startsWith(prefix))
      .map((k) => [k.slice(prefix.length), Number(read(local, k))]);
  } catch {
    return [];
  }
}

/**
 * A failed chunk load reloads the page once: true the first time for `url` in this tab, false when the reload
 * of that address failed again (the error state shows then, no loop).
 */
export function takeChunkReload(url: string): boolean {
  if (read(session, CHUNK_RELOADED) === url) return false;
  write(session, CHUNK_RELOADED, url);
  return true;
}

/** The query history shows the newest 50 of a person; a dashboard may have 48 charts. */
const RUNS_KEPT = 500;

/** The ids of the queries that dashboards ran in this browser. The query history does not say that a dashboard ran one. */
export function dashboardRuns(): ReadonlySet<string> {
  return new Set((read(local, DASHBOARD_RUNS) ?? "").split("\n").filter(Boolean));
}

export function rememberDashboardRuns(ids: readonly string[]): void {
  const held = dashboardRuns();
  const added = ids.filter((id) => !held.has(id));
  if (added.length > 0) write(local, DASHBOARD_RUNS, [...held, ...added].slice(-RUNS_KEPT).join("\n"));
}

/** `url` loaded: a later failure there may reload once again. */
export function chunkLoaded(url: string): void {
  if (read(session, CHUNK_RELOADED) === url) write(session, CHUNK_RELOADED, null);
}

/** The workspaces already redirected in this page load: the answer when storage is off (once per load at worst). */
const setupShown = new Set<string>();

/**
 * True the first time since the last sign-in for workspace `ws`, and remembers it for every tab: Home then opens the
 * setup page once, and neither "Go to Home" nor a new tab sends the person back there.
 */
export function takeSetupRedirect(ws: string): boolean {
  if (setupShown.has(ws)) return false;
  setupShown.add(ws);
  const shown = (read(local, SETUP_SHOWN) ?? "").split("\n").filter(Boolean);
  if (shown.includes(ws)) return false;
  write(local, SETUP_SHOWN, [...shown, ws].join("\n"));
  return true;
}

/** Forgets the redirects, for a new person: called by the sign-in page, a finished setup link and an accepted invitation. */
export function forgetSetupRedirects(): void {
  setupShown.clear();
  write(local, SETUP_SHOWN, null);
}
