// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How a form's steps hang together: which one may follow which, and what follows a changed name or a removed step.
// Loaded with the fields and not with the page, which has little room.
import { KEY, type JobFormValues, type TaskValues } from "./form.ts";

/** The keys task `i` may follow, as typed: those of the tasks that do not themselves wait for it, directly or through
 *  others. */
export function afterChoices(v: JobFormValues, i: number): string[] {
  const later = new Set([i]);
  // A set gives what is added while it is walked, so this reaches every task down the line.
  for (const at of later)
    v.tasks.forEach((t, j) => {
      if (t.after.includes(v.tasks[at]?.known ?? "")) later.add(j);
    });
  return v.tasks.flatMap((t, j) => (!later.has(j) && KEY.test(t.key.trim()) ? [t.key.trim()] : []));
}

/** What a loop's list is read from, when it is a value of a step it follows and not written in the job. */
export const listFrom = (of: TaskValues["saved"]) => {
  const items = of?.items as { task: string } | readonly string[] | null | undefined;
  return items && "task" in items ? items : undefined;
};

/** A condition with the steps it reads by the names `name` gives them, all at once; what is in quotes stays. */
export const named = (expression: string, name: (up: string) => string) =>
  expression.replace(/(["'])(?:\\.|(?!\1).)*\1|(\btasks\s*\.\s*)(\w+)/g, (all, _quote, tasks?: string, up?: string) =>
    up ? tasks + name(up) : all,
  );

/**
 * Lets the `after` lists follow renamed keys. A task whose key another task has too (or whose new key is still the
 * one by which another is known) keeps its old place in the lists until that is corrected, so a typing mistake never
 * moves a dependency to another task. All renames apply at once: two tasks may swap their keys.
 */
export function settleKeys(v: JobFormValues): void {
  const key = (t: TaskValues) => t.key.trim();
  let moved = v.tasks.filter((t) => key(t) !== t.known && KEY.test(key(t)));
  for (;;) {
    const free = moved.filter(
      (t) => !v.tasks.some((o) => o !== t && (key(o) === key(t) || (o.known === key(t) && !moved.includes(o)))),
    );
    if (free.length === moved.length) break;
    moved = free;
  }
  const to = new Map(moved.map((t) => [t.known, key(t)]));
  for (const t of v.tasks) {
    t.after = t.after.map((k) => to.get(k) ?? k);
    t.expression = named(t.expression, (k) => to.get(k) ?? k);
    if (t.when) t.when = Object.fromEntries(Object.entries(t.when).map(([k, on]) => [to.get(k) ?? k, on]));
    // A loop's list may be a value of a step it follows.
    const from = listFrom(t.saved);
    if (from) t.saved = { ...t.saved!, items: { ...from, task: to.get(from.task) ?? from.task } };
  }
  for (const t of moved) t.known = key(t);
}

/** Removes task `i` and the key it is known by from every `after` list. */
export function removeTask(v: JobFormValues, i: number): void {
  const [gone] = v.tasks.splice(i, 1);
  for (const t of v.tasks) t.after = t.after.filter((k) => k !== gone?.known);
  settleKeys(v);
}
