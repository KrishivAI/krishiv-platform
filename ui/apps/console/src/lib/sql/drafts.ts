// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { nameParts } from "#lib/catalog/objects.ts";
import { qualified } from "#lib/catalog/names.ts";
import { onOtherPerson } from "#lib/person.ts";
import { rememberSqlJobs, sqlJobs } from "#lib/prefs.ts";
import { parseJobs, storeJobs, withJob, withoutJob, type Jobs, type Made } from "./scheduled.ts";
import { DRAFT } from "./tabs.ts";
import type { QueryValues } from "./query-values.svelte.ts";

/**
 * A new query's text until its first save makes it a file, per workspace, kept across navigation within the
 * console. Not in browser storage: SQL may hold what storage must not.
 */
export const drafts: Record<string, string> = {};

/** The values of the parameters a text brought into the new query from a saved query. */
export const draftValues: Record<string, QueryValues> = {};

/** The job made of a workspace's new query: it runs that text, so it is kept as long as the text is. */
export const draftJobs: Record<string, Made> = {};

/** The values given to each saved query's parameters, by the query's id, while the console is open. */
export const givenValues: Record<string, QueryValues> = {};

/** The jobs the browser's storage did not take, by person and workspace: known while the console is open. */
const unstored: Record<string, Jobs> = {};
const jobListeners = new Set<() => void>();

/** The jobs `person` made here from the queries of a workspace, by the query's path. */
export const jobsMade = (person: string, ws: string): Jobs => ({
  ...(unstored[`${person}\n${ws}`] ?? parseJobs(sqlJobs(person, ws))),
  ...(draftJobs[ws] && { [DRAFT]: draftJobs[ws] }),
});

/** Where the jobs of saved queries are kept by the query's id as well: no workspace has this name. */
const BY_QUERY = "";

/** The job `person` made here from the saved query `id`, also under another name of its workspace or of its own. */
export const jobOfQuery = (person: string, id: string | undefined): Made | undefined =>
  id === undefined ? undefined : jobsMade(person, BY_QUERY)[id];

/** Forgets the job that is gone by its query's path and id. Another job made of the query since stays. */
export function forgetJob(person: string, ws: string, path: string, gone: Made): void {
  const without = (at: string) => (held: Jobs) => (held[at]?.job === gone.job ? withoutJob(held, at) : held);
  changeJobsMade(person, ws, without(path));
  if (gone.query) changeJobsMade(person, BY_QUERY, without(gone.query));
}

/** Changes them, whether the workspace shows or not, and tells the page that shows. */
export function changeJobsMade(person: string, ws: string, change: (held: Jobs) => Jobs): void {
  keepJobs(person, ws, change);
  for (const listener of jobListeners) listener();
}

function keepJobs(person: string, ws: string, change: (held: Jobs) => Jobs): void {
  const before = jobsMade(person, ws);
  const next = change(before);
  if (ws !== BY_QUERY)
    for (const [path, made] of Object.entries(next)) {
      const { query } = made;
      if (query && made !== before[path]) keepJobs(person, BY_QUERY, (held) => withJob(held, query, made));
    }
  if (next[DRAFT]) draftJobs[ws] = next[DRAFT];
  else delete draftJobs[ws];
  const stored = storeJobs(next);
  rememberSqlJobs(person, ws, stored);
  if (sqlJobs(person, ws) === stored) delete unstored[`${person}\n${ws}`];
  else unstored[`${person}\n${ws}`] = withoutJob(next, DRAFT);
}

/** Calls `listener` after each change of the jobs, also one an earlier page asked for. Returns the call that stops it. */
export function onJobsMade(listener: () => void): () => void {
  jobListeners.add(listener);
  return () => void jobListeners.delete(listener);
}

/** The workspaces whose new query is to open next, not the tab that showed last: it was given a text to show. */
export const draftAsked = new Set<string>();

const added = new Set<(ws: string) => void>();

/** Puts `text` into the workspace's new query, under what the person already typed there: nothing is lost. */
export function addToDraft(ws: string, text: string): void {
  const typed = drafts[ws]?.trimEnd();
  drafts[ws] = typed ? `${typed}\n\n${text}` : text;
  for (const listener of added) listener(ws);
}

/** The text `startDraft` put into a workspace's new query: the console's, not the person's. */
const started: Record<string, string> = {};

/** The text `startDraft` put under what the person typed, last of all. */
const under: Record<string, string> = {};

/** Which text a workspace's new query is: a job made of an earlier one is not this one's. */
const turns: Record<string, number> = {};
let turn = 0;
/** The number of a workspace without one of its own: a new one for each person. */
let first = 0;
export const draftTurn = (ws: string): number => turns[ws] ?? first;

onOtherPerson(() => {
  first = ++turn;
  draftAsked.clear();
  for (const held of [drafts, draftValues, draftJobs, givenValues, started, under, turns, unstored])
    for (const key in held) delete held[key];
});

/** The workspace's new query is a saved one now: the next is another. */
export function endDraft(ws: string): void {
  for (const held of [drafts, draftValues, draftJobs, started, under]) delete held[ws];
  turns[ws] = ++turn;
}

/**
 * The query a table's Query button opens, from the dotted name in the address (`?from=`). Anyone can write an address,
 * so the name is read as one to three parts and quoted again: it never becomes other SQL. Undefined for anything else.
 */
export function startText(from: string): string | undefined {
  const parts = nameParts(from);
  if (parts.length > 3 || parts.some((p) => p.trim() === "")) return undefined;
  return `SELECT *\nFROM ${qualified(...parts)}\nLIMIT 100`;
}

/** Starts the workspace's new query with `text`: in place of the console's own text (and the values given for it),
 * under what the person typed, once when the same is asked again. `values` are the ones the text comes with. Says
 * whether another query took the place: another text, or the same one with other values. */
export function startDraft(ws: string, text: string, starter: string, values?: QueryValues): boolean {
  const now = drafts[ws];
  if (now?.trim() && now !== starter && now !== started[ws]) {
    if (under[ws] !== text || !now.trimEnd().endsWith(`\n\n${text.trimEnd()}`)) addToDraft(ws, text);
    under[ws] = text;
    return false;
  }
  // What a job of each would run.
  const runs = (sql: string, given?: QueryValues) => JSON.stringify(given?.forJob(sql) ?? { sql, parameters: [] });
  const other = now === undefined || runs(now, draftValues[ws]) !== runs(text, values);
  drafts[ws] = text;
  started[ws] = text;
  delete draftValues[ws];
  if (other) turns[ws] = ++turn;
  return other;
}

/** The text of a new query nobody has typed in yet, which is never saved as a file. */
export function starterOf(ws: string, starter: string): string {
  const text = started[ws];
  return text !== undefined && drafts[ws] === text ? text : starter;
}

/**
 * Calls `listener` with the workspace each time `addToDraft` adds text, so a new query already open in an editor
 * shows it (the editor reads `drafts` only when it opens). Returns the call that stops it.
 */
export function onDraftAdded(listener: (ws: string) => void): () => void {
  added.add(listener);
  return () => added.delete(listener);
}
