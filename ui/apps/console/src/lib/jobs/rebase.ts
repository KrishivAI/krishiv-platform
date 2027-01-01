// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An edit put on the version someone else saved meanwhile. Loaded only when a save was refused for it.
import type { JobFormValues, TaskValues } from "./form.ts";
import type { Job } from "./model";
import { jobForm } from "./saved.ts";

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/** `mine` with what is in it as in `was` taken from `now`. */
function follow<T extends object>(mine: T, was: T, now: T, but: readonly (keyof T)[] = []): T {
  const out = { ...now };
  for (const k of Object.keys({ ...was, ...mine }) as (keyof T)[])
    if (but.includes(k) || !same(mine[k], was[k])) out[k] = mine[k];
  return out;
}

/** What is typed (`v`, from the job `before`), on the version someone else saved meanwhile (`fresh`): only what this
 *  person changed is theirs, and the rest, also what the form does not show, is as that version has it. Steps,
 *  schedules and parameters are this person's lists once one of them was changed. */
export function rebase(v: JobFormValues, before: Job, fresh: Job): JobFormValues {
  const was = jobForm(before);
  const now = jobForm(fresh);
  const out = follow(v, was, now);
  // What a step follows and on which branch, by the names the steps have here; "" for one that is not here.
  const here = (key: string) => v.tasks.find((t) => t.saved?.key === key)?.known ?? "";
  const links = ({ after, when }: TaskValues) => ({
    after: after.map(here),
    ...(when ? { when: Object.fromEntries(Object.entries(when).map(([up, on]) => [here(up), on])) } : {}),
  });
  if (!same(v.tasks, was.tasks))
    out.tasks = v.tasks.map((t) => {
      const by = (all: JobFormValues) => all.tasks.find((o) => o.saved?.key === t.saved?.key);
      const [a, b] = t.saved ? [by(was), by(now)] : [];
      // Of another kind by now, its fields are not the ones that were changed.
      if (!a || !b || a.kind !== b.kind) return t;
      const out = follow(t, a, b, ["key", "known"]);
      delete out.when;
      // A branch without its step would be dropped: both are theirs, or both stay as they are here.
      const mine = { after: t.after, ...(t.when ? { when: t.when } : {}) };
      const theirs = links(b);
      return { ...out, ...(same(mine, links(a)) && !theirs.after.includes("") ? theirs : mine) };
    });
  return out;
}
