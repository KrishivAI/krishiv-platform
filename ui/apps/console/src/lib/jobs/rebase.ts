// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An edit put on the version someone else saved meanwhile. Loaded only when a save was refused for it.
import * as m from "#lib/i18n/gen/jobs-rebase.ts";
import type { JobFormValues, TaskValues } from "./form.ts";
import type { Job } from "./model";
import { jobForm } from "./saved.ts";

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const among = (all: readonly unknown[], x: unknown) => all.some((o) => same(o, x));

/** `mine` with what is in it as in `was` taken from `now`. */
function follow<T extends object>(mine: T, was: T, now: T, but: readonly (keyof T)[] = []): T {
  const out = { ...now };
  for (const k of Object.keys({ ...was, ...mine }) as (keyof T)[])
    if (but.includes(k) || !same(mine[k], was[k])) out[k] = mine[k];
  return out;
}

/** What is typed (`v`, from the job `before`), on the version someone else saved meanwhile (`fresh`): only what this
 *  person changed is theirs, and the rest, also what the form does not show, is as that version has it. Of the steps,
 *  schedules and parameters, those the other person added come along and those they removed go, unless changed here.
 *  `said` is for the person: that someone saved meanwhile, and which steps may be one and the same. */
export function rebase(v: JobFormValues, before: Job, fresh: Job): { values: JobFormValues; said: string } {
  const was = jobForm(before);
  const now = jobForm(fresh);
  const to = renames(was.tasks, now.tasks);
  const { tasks, twins } = steps(taken(v.tasks, to), renamed(was.tasks, to), now.tasks);
  return {
    values: {
      ...follow(v, was, now),
      tasks,
      triggers: schedules(v.triggers, was.triggers, now.triggers),
      parameters: parameters(v.parameters, was.parameters, now.parameters),
    },
    said: [m.conflict({ current: fresh.current_version }), ...twins.map((t) => m.twins(t))].join(" "),
  };
}

const saved = (all: readonly TaskValues[], key: string | undefined) =>
  key === undefined ? undefined : all.find((t) => t.saved?.key === key);
/** A step without its name and without what it follows. */
const own = (t: TaskValues) => ({
  ...t,
  key: "",
  known: "",
  after: [],
  when: undefined,
  saved: { ...t.saved, key: "", after: undefined, when: undefined },
});

type Names = ReadonlyMap<string, string>;
/** What a step follows, by the names of `to`. */
const linked = ({ after, when }: TaskValues, to: Names) => ({
  after: after.map((up) => to.get(up) ?? up),
  ...(when ? { when: Object.fromEntries(Object.entries(when).map(([up, on]) => [to.get(up) ?? up, on])) } : {}),
});
const renamed = (all: TaskValues[], to: Names): TaskValues[] =>
  all.map((t) => {
    const key = to.get(t.key) ?? t.key;
    return { ...t, ...linked(t, to), key, known: key, saved: { ...t.saved, key } };
  });

/** The steps the other person gave a new name, by their old one. A name is all that tells a step, so one that is gone
 *  and a new one are the same when they do the same after the same steps, or when no others do the same. */
function renames(was: TaskValues[], now: TaskValues[]): Names {
  const to = new Map<string, string>();
  const gone = () => was.filter((a) => !to.has(a.key) && !saved(now, a.key));
  const added = () => now.filter((b) => !saved(was, b.key) && ![...to.values()].includes(b.key));
  const find = (): [TaskValues, TaskValues] | undefined => {
    const pairs = gone().flatMap((a) =>
      added()
        .filter((b) => same(own(a), own(b)))
        .map((b): [TaskValues, TaskValues] => [a, b]),
    );
    return (
      pairs.find(([a, b]) => same(linked(a, to), linked(b, new Map()))) ??
      pairs.find(([a, b]) => pairs.every((p) => (p[0] === a) === (p[1] === b)))
    );
  };
  for (let pair = find(); pair; pair = find()) to.set(pair[0].key, pair[1].key);
  return to;
}

/** The steps here with the names of `to`, except where a step was renamed here too or another one has the name. */
function taken(v: TaskValues[], to: Names): TaskValues[] {
  const here = new Map<string, string>();
  for (const t of v) {
    const old = t.saved?.key;
    const name = old === undefined ? undefined : to.get(old);
    if (
      name !== undefined &&
      t.key === old &&
      t.known === old &&
      !v.some((o) => o.known === name || o.key.trim() === name)
    )
      here.set(old, name);
  }
  return v.map((t) => ({
    ...t,
    ...linked(t, here),
    ...(here.has(t.known) ? { key: here.get(t.known) ?? "", known: here.get(t.known) ?? "" } : {}),
    ...(t.saved ? { saved: { ...t.saved, key: to.get(t.saved.key) ?? t.saved.key } } : {}),
  }));
}

/** The steps, and those (`twins`) that the other person took out and that stay for what was changed here, each with
 *  their new ones of its kind: it may be one of them, renamed and changed. */
function steps(
  v: TaskValues[],
  was: TaskValues[],
  now: TaskValues[],
): { tasks: TaskValues[]; twins: { step: string; others: string }[] } {
  // The names the steps have here, by the key each was saved with.
  const names = new Map(v.flatMap((t) => (t.saved ? [[t.saved.key, t.known]] : [])));
  const here = (key: string) => names.get(key) ?? "";
  const branches = (when: TaskValues["when"] = {}) =>
    Object.fromEntries(Object.entries(when).map(([up, on]) => [here(up), on]));
  const links = ({ after, when }: TaskValues) => ({
    after: after.map(here),
    ...(when ? { when: branches(when) } : {}),
  });
  /** What `t` follows: as they have it, without what was taken out here and with what was put in here. The form shows no
   *  branch, so each is theirs. */
  const follows = (t: TaskValues, a: TaskValues, b: TaskValues) => {
    const theirs = b.after.filter((up) => !a.after.includes(up) || t.after.includes(here(up))).map(here);
    const mine = t.after.filter((up) => !a.after.some((k) => here(k) === up));
    const all = b.after.map(here);
    const when = {
      ...Object.fromEntries(Object.entries(t.when ?? {}).filter(([up]) => mine.includes(up) && !all.includes(up))),
      ...branches(b.when),
    };
    return { after: [...new Set([...theirs, ...mine])], ...(Object.keys(when).length > 0 ? { when } : {}) };
  };

  // Their new steps, and one removed here that a step of theirs follows by now: that one would else run without it.
  const more = new Set<TaskValues>();
  const add = (t: TaskValues) => {
    if (more.has(t)) return;
    more.add(t);
    const key = t.saved?.key ?? t.key;
    let name = key;
    // Free here, and not the name of another one of theirs: that one may come after this one.
    const used = () =>
      v.some((o) => o.known === name || o.key.trim() === name) ||
      (name !== key && (saved(now, name) !== undefined || [...names.values()].includes(name)));
    for (let n = 2; used(); n++) name = `${key.slice(0, 60)}_${n}`;
    names.set(key, name);
    bring(t.after);
  };
  const bring = (after: string[]) => {
    for (const up of after) {
      const other = saved(now, up);
      if (other && !saved(v, up)) add(other);
    }
  };
  for (const t of now) if (!saved(was, t.key)) add(t);
  for (const t of v) {
    const a = saved(was, t.saved?.key);
    const b = saved(now, t.saved?.key);
    if (a && b) bring(b.after.filter((up) => !a.after.includes(up)));
  }

  const merged = v.map((t) => {
    const a = saved(was, t.saved?.key);
    const b = saved(now, t.saved?.key);
    if (!a || !b)
      return { t, gone: !!a && t.key === a.key && same(own(t), own(a)) && same(t.after, a.after.map(here)) };
    // Of another kind by now, its fields are not the ones that were changed.
    const kept = a.kind !== b.kind && !same(own(t), own(a));
    const out = kept
      ? { ...t, saved: { ...t.saved, key: b.key, run_if: b.saved?.run_if } }
      : follow(t, a, b, ["key", "known"]);
    delete out.when;
    return { t: { ...out, ...follows(t, a, b) }, gone: false };
  });
  // One they removed stays while a step here follows it.
  for (let again = true; again;) {
    again = false;
    for (const m of merged)
      if (m.gone && merged.some((o) => !o.gone && o.t.after.includes(m.t.known))) {
        m.gone = false;
        again = true;
      }
  }

  const out = merged.filter((m) => !m.gone).map((m) => m.t);
  // Each of theirs behind the step it stands behind there.
  now.forEach((t, i) => {
    if (!more.has(t)) return;
    const before = now.slice(0, i).map((o) => o.key);
    const at = out.findLastIndex((o) => o.saved !== undefined && before.includes(o.saved.key));
    const name = here(t.key);
    // `links` has the branch, by the names here, whenever `t` has one.
    out.splice(at + 1, 0, { ...t, ...links(t), key: name, known: name });
  });
  const twins = out.flatMap((t) => {
    if (!saved(was, t.saved?.key) || saved(now, t.saved?.key)) return [];
    const others = now.filter((b) => b.kind === t.kind && !saved(was, b.key)).map((b) => here(b.key));
    return others.length > 0 ? [{ step: t.key, others: others.join(", ") }] : [];
  });
  return { tasks: out, twins };
}

/** A schedule has no name, so nothing says which one a new one was before: none of theirs is left out, also where this
 *  person changed or removed one that may have been the same. The form shows them all before the next Save. */
function schedules<T>(v: T[], was: T[], now: T[]): T[] {
  const out = v.filter((t) => among(now, t) || !among(was, t));
  // Each of theirs behind the one it stands behind there.
  now.forEach((t, i) => {
    if (among(was, t) || among(out, t)) return;
    out.splice(out.findLastIndex((o) => among(now.slice(0, i), o)) + 1, 0, t);
  });
  return out;
}

function parameters<T extends { name: string }>(v: T[], was: T[], now: T[]): T[] {
  const of = (all: T[], { name }: T) => all.find((p) => p.name.trim() === name.trim());
  return [
    ...v.flatMap((p) => (among(was, p) ? [of(now, p)].filter((n) => n !== undefined) : [p])),
    ...now.filter((p) => !of(was, p) && !of(v, p)),
  ];
}
