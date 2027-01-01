// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An edit put on the version someone else saved meanwhile. Loaded only when a save was refused for it.
import * as m from "#lib/i18n/gen/jobs-rebase.ts";
import { definitionOf, emptyJobForm, listFrom, named, type JobFormValues, type TaskValues } from "./form.ts";
import type { Job } from "./model";
import { jobForm } from "./saved.ts";

/** The order of the names in an object says nothing, as in `when` or a job's parameters. */
const inOrder = (x: unknown) =>
  JSON.stringify(x, (_, v: unknown) =>
    v && typeof v === "object" && !Array.isArray(v)
      ? Object.fromEntries(Object.entries(v).sort(([a], [b]) => (a < b ? -1 : 1)))
      : v,
  );
const same = (a: unknown, b: unknown) => inOrder(a) === inOrder(b);
const among = (all: readonly unknown[], x: unknown) => all.some((o) => same(o, x));

/** The form as a save sends it: blanks around a text and empty statement boxes do not count, so they are no change. */
const asSent = (v: JobFormValues): JobFormValues => ({
  ...v,
  name: v.name.trim(),
  tasks: v.tasks.map((t) => ({
    ...t,
    statements: t.statements
      .map((s) => s.trim())
      .filter((s, i, all) => s !== "" || (i === 0 && all.every((o) => o === ""))),
    file: t.file.trim(),
    expression: t.expression.trim(),
    job: t.job.trim(),
    retries: t.retries.trim(),
    backoff: t.backoff.trim(),
    timeoutMin: t.timeoutMin.trim(),
  })),
  triggers: v.triggers.map((t) => ({ ...t, expression: t.expression.trim() })),
  parameters: v.parameters.map((p) => ({ ...p, name: p.name.trim() })),
  timeoutMin: v.timeoutMin.trim(),
  compute: v.compute.trim(),
});

/** The branch a step is on after `up`. A step may be named `constructor`, which every object has. */
const branch = (when: TaskValues["when"], up: string) => (when && Object.hasOwn(when, up) ? when[up] : undefined);
/** A step that the version before the other person's did not have any more is one from here by now, whatever they name
 *  by its old key since. */
const ownSteps = (v: TaskValues[], was: TaskValues[]): TaskValues[] =>
  v.map((t) => (t.saved && !saved(was, t.saved.key) ? { ...t, saved: { ...t.saved, key: "" } } : t));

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
export function rebase(typed: JobFormValues, before: Job, fresh: Job): { values: JobFormValues; said: string } {
  const [v, was, now] = [typed, jobForm(before), jobForm(fresh)].map(asSent) as [
    JobFormValues,
    JobFormValues,
    JobFormValues,
  ];
  const typedSteps = ownSteps(v.tasks, was.tasks);
  const to = renames(typedSteps, was.tasks, now.tasks);
  const { tasks, twins, added, free } = steps(taken(typedSteps, to), renamed(was.tasks, to), now.tasks);
  return {
    values: {
      ...follow(v, was, now),
      tasks,
      triggers: schedules(v.triggers, was.triggers, now.triggers),
      parameters: parameters(v.parameters, was.parameters, now.parameters),
    },
    said: [
      m.conflict({ current: fresh.current_version }),
      ...twins.map((t) => m.twins(t)),
      ...added.map((t) => m.added(t)),
      ...free.map((t) => m.free(t)),
    ].join(" "),
  };
}

const saved = (all: readonly TaskValues[], key: string | undefined) =>
  key === undefined ? undefined : all.find((t) => t.saved?.key === key);

type Saved = TaskValues["saved"];
/** `of` with the step a loop's list comes from by the name `name` gives it. */
const sourced = <S extends Saved>(of: S, name: (up: string) => string): S => {
  const from = listFrom(of);
  return from ? { ...of, items: { ...from, task: name(from.task) } } : of;
};
/** A step without its name and without what it follows. */
const own = (t: TaskValues) => ({
  ...t,
  key: "",
  known: "",
  after: [],
  when: undefined,
  saved: { ...sourced(t.saved, () => ""), key: "" },
});
/** What a step does and after which ends of those before it, as it is sent: also one typed here, which has nothing
 *  saved. */
const does = (t: TaskValues) => [
  definitionOf({ ...emptyJobForm(), tasks: [{ ...t, key: "", after: [] }] }).tasks,
  t.saved?.run_if ?? "all_succeeded",
];

/** What a step works on, without how often and how long it is tried and after which ends of those before it. */
const body = (t: TaskValues) => {
  const { saved, ...rest } = own(t);
  return { ...rest, retries: "", backoff: "", timeoutMin: "", saved: { ...saved, run_if: "", capture_result: "" } };
};

type Names = ReadonlyMap<string, string>;
/** A step with the names `name` gives those it follows, its condition reads and its loop's list comes from. */
const linked = (t: TaskValues, name: (up: string) => string): TaskValues => ({
  ...t,
  expression: named(t.expression, name),
  after: t.after.map(name),
  ...(t.when ? { when: Object.fromEntries(Object.entries(t.when).map(([up, on]) => [name(up), on])) } : {}),
  saved: sourced(t.saved, name),
});
/** What a step follows, once each: the server takes a name given twice as one, and their order says nothing. */
const behind = (t: TaskValues) => [...new Set(t.after)].sort();
const ups = (t: TaskValues) => [t.expression, behind(t), t.when, t.saved?.items];
const by = (to: Names) => (up: string) => to.get(up) ?? up;
/** Whether a new step here (`t`) and one of theirs are the same one: they do the same after the same steps and on the
 *  same branches, where `name` gives the steps theirs follows their names here. Waiting for what either one waits for
 *  would not do: those may be on opposite branches, and it would never run. */
const one = (t: TaskValues, theirs: TaskValues, name: (up: string) => string) => {
  const b = linked(theirs, name);
  return same([does(t), t.when, behind(t)], [does(b), b.when, behind(b)]);
};
const renamed = (all: TaskValues[], to: Names): TaskValues[] =>
  all.map((t) => {
    const key = by(to)(t.key);
    return { ...linked(t, by(to)), key, known: key, saved: { ...sourced(t.saved, by(to)), key } };
  });

/** The steps the other person gave a new name, by their old one. A name is all that tells a step, so one that is gone
 *  and a new one are the same when they do the same after the same steps, or when no others do the same. One that was
 *  given the same new name here, and does the same by now, is the same too, whatever both changed. So is one that still
 *  works on the same there; and then a copy of the old one that stands elsewhere is not it. */
function renames(v: TaskValues[], was: TaskValues[], now: TaskValues[]): Names {
  const to = new Map<string, string>();
  // By the key each was saved with and not by its name here, and then by the one it has there.
  const old = new Map(v.flatMap((t) => (t.saved?.key ? [[t.known, t.saved.key]] : [])));
  // A new step here is one of theirs only when it is the same one, whatever old name it has: its own by theirs.
  const met = new Map<string, string>();
  const there = (up: string) => {
    const key = old.get(up);
    return key === undefined ? ([...met].find(([, mine]) => mine === up)?.[0] ?? "") : by(to)(key);
  };
  const here = (up: string) => met.get(up) ?? [...old.keys()].find((mine) => there(mine) === up) ?? "";
  const alike = (a: TaskValues) => {
    const t = saved(v, a.key);
    const b = t && saved(now, t.key.trim());
    if (!b || to.has(a.key) || saved(now, a.key) || saved(was, b.key) || [...to.values()].includes(b.key)) return false;
    return same(does(linked(t, there)), does(b)) && !!to.set(a.key, b.key);
  };
  const gone = () => was.filter((a) => !to.has(a.key) && !saved(now, a.key));
  const added = () => now.filter((b) => !saved(was, b.key) && !met.has(b.key) && ![...to.values()].includes(b.key));
  // Their new step of its kind that has the name `a` got here.
  const claim = (a: TaskValues) => {
    const t = saved(v, a.key);
    const o = t && saved(added(), t.key.trim());
    return o?.kind === a.kind ? o : undefined;
  };
  // Whether theirs (`b`) may be `a` by a new name: a step not told yet may be any other such one, but no one that is
  // told. Not when another new one of theirs has the name of `a` here and does the same: then it is that one.
  const maybe = (a: TaskValues, b: TaskValues) => {
    const open = (all: TaskValues[]) => (up: string) => (saved(all, up) ? "" : by(to)(up));
    const [was, now] = [open(gone()), open(added())];
    const t = saved(v, a.key);
    const o = t && saved(added(), t.key.trim());
    const place = (s: TaskValues, name: (up: string) => string) => [
      behind(linked(s, name)),
      Object.entries(s.when ?? {})
        .map(([up, on]) => [name(up), on].join())
        .sort(),
    ];
    return (
      same(own(linked(a, was)), own(linked(b, now))) &&
      ([undefined, b].includes(claim(a)) || same(place(a, was), place(b, now))) &&
      !(o && same(does(linked(t, (up) => was(there(up)))), does(linked(o, now))))
    );
  };
  const both = (t: TaskValues) => {
    const b = t.saved?.key ? undefined : added().find((o) => o.key === t.key.trim());
    if (!b || gone().some((a) => maybe(a, b))) return false;
    return one(t, b, here) && !!met.set(b.key, t.known);
  };
  const find = (): [TaskValues, TaskValues] | undefined => {
    const pairs = gone().flatMap((a) =>
      added()
        .filter((b) => same(own(linked(a, by(to))), own(b)))
        .map((b): [TaskValues, TaskValues] => [a, b]),
    );
    const exact = pairs.find(([a, b]) => same(ups(linked(a, by(to))), ups(b)));
    if (exact) return exact;
    // From here on it is a guess, and a wrong one must not take a step from behind its condition: what is not on the
    // same branches stays a step of its own, beside theirs.
    const guess = (a: TaskValues, b: TaskValues) => same(linked(a, by(to)).when, b.when);
    const only = pairs.find(
      ([a, b]) => guess(a, b) && [undefined, b].includes(claim(a)) && pairs.every((p) => (p[0] === a) === (p[1] === b)),
    );
    if (only) return only;
    for (const a of gone()) {
      const [b, old] = [claim(a), linked(a, by(to))];
      if (!b || !guess(a, b) || !same(body(old), body(b))) continue;
      // Another one may be it just as well, unless this one also stands where it stood.
      if (same(ups(old), ups(b)) || !pairs.some((p) => p[0] === a && p[1] !== b)) return [a, b];
    }
    return undefined;
  };
  // Asked once more after each, as one that reads it can be the same only then.
  for (;;) {
    if (was.some(alike) || v.some(both)) continue;
    const pair = find();
    if (!pair) return to;
    to.set(pair[0].key, pair[1].key);
  }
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
    ...linked(t, by(here)),
    ...(here.has(t.known) ? { key: here.get(t.known) ?? "", known: here.get(t.known) ?? "" } : {}),
    ...(t.saved ? { saved: { ...sourced(t.saved, by(here)), key: by(to)(t.saved.key) } } : {}),
  }));
}

/** The steps, and those (`twins`) that the other person took out and that stay for what was changed here, each with
 *  their new ones of its kind: it may be one of them, renamed and changed. A step that both added alike, by one name, is
 *  one step; `added` are theirs that got another name, as a step here has it. `free` are those that ran on one branch
 *  of a step that is no condition any more. */
function steps(
  typed: TaskValues[],
  was: TaskValues[],
  now: TaskValues[],
): {
  tasks: TaskValues[];
  twins: { step: string; others: string }[];
  added: { step: string; other: string }[];
  free: { step: string; up: string }[];
} {
  // The names the steps have here, by the key each was saved with.
  const names = new Map(typed.flatMap((t) => (t.saved?.key ? [[t.saved.key, t.known]] : [])));
  const v = [...typed];
  // One both added alike, by one name, is one step. What it reads and waits for must be the same steps too and not only
  // have one name: so these come first, and it is asked once more after each.
  const alike = (t: TaskValues, i: number) => {
    const key = t.key.trim();
    const b = t.saved?.key || saved(was, key) ? undefined : saved(now, key);
    if (!b || names.has(b.key) || typed.findIndex((o) => o.key.trim() === key) !== i) return false;
    if (!one(t, b, (up) => names.get(up) ?? "")) return false;
    v[i] = { ...t, saved: b.saved };
    return !!names.set(b.key, t.known);
  };
  while (v.some(alike));
  const here = (key: string) => names.get(key) ?? "";
  const branches = (when: TaskValues["when"] = {}) =>
    Object.fromEntries(Object.entries(when).map(([up, on]) => [here(up), on]));
  const reads = (t: TaskValues) => ({ expression: named(t.expression, (up) => here(up) || up) });
  const links = ({ after, when }: TaskValues) => ({
    after: after.map(here),
    ...(when ? { when: branches(when) } : {}),
  });
  const savedAs = (b: TaskValues) => sourced(b.saved, (up) => here(up) || up);
  /** What `t` follows: as they have it, without what was taken out here and with what was put in here. The form shows no
   *  branch, so each is theirs, but for one that a step kept from before the last conflict (`kept`) has. */
  const follows = (t: TaskValues, a: TaskValues, b: TaskValues) => {
    const theirs = b.after.filter((up) => !a.after.includes(up) || t.after.includes(here(up))).map(here);
    const mine = t.after.filter((up) => !a.after.some((k) => here(k) === up));
    const all = b.after.map(here);
    const [on, by] = [branches(a.when), branches(b.when)];
    const when: Record<string, boolean> = {};
    for (const up of Object.keys({ ...by, ...t.when })) {
      const ours = t.after.includes(up) && (!all.includes(up) || branch(t.when, up) !== branch(on, up));
      const is = branch(ours ? t.when : by, up);
      if (is !== undefined) when[up] = is;
    }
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
  for (const t of now) if (!saved(was, t.key) && !saved(v, t.key)) add(t);
  /** Of another kind by now and changed here: the step from here stays whole, also what it follows and on which branch,
   *  since theirs was set for another step. */
  const kept = (t: TaskValues, a: TaskValues, b: TaskValues) =>
    a.kind !== b.kind && !same(own(t), own({ ...a, ...reads(a) }));
  for (const t of v) {
    const a = saved(was, t.saved?.key);
    const b = saved(now, t.saved?.key);
    if (b && !(a && kept(t, a, b))) bring(b.after.filter((up) => !a?.after.includes(up)));
  }

  const merged = v.map((t) => {
    const a = saved(was, t.saved?.key);
    const b = saved(now, t.saved?.key);
    // Added by both alike.
    if (!a && b) return { t: { ...t, saved: savedAs(b) }, gone: false };
    if (!a || !b)
      return {
        t,
        gone: !!a && t.key === a.key && same(own(t), own({ ...a, ...reads(a) })) && same(t.after, a.after.map(here)),
      };
    if (kept(t, a, b)) return { t, gone: false };
    const out = follow(t, { ...a, ...reads(a) }, { ...b, ...reads(b) }, ["key", "known"]);
    delete out.when;
    // The form changes nothing of what is saved with a step but the name of the one a loop's list comes from. What else
    // differs is of a step kept at the last conflict (`kept`), and stays with it.
    const held = t.saved && follow(t.saved, savedAs(a)!, savedAs(b)!);
    return { t: { ...out, saved: held, ...follows(t, a, b) }, gone: false };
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
    out.splice(at + 1, 0, { ...t, saved: savedAs(t), ...reads(t), ...links(t), key: name, known: name });
  });
  const twins = out.flatMap((t) => {
    if (!saved(was, t.saved?.key) || saved(now, t.saved?.key)) return [];
    const others = now.filter((b) => b.kind === t.kind && !saved(was, b.key)).map((b) => here(b.key));
    return others.length > 0 ? [{ step: t.key, others: others.join(", ") }] : [];
  });
  const added = [...more].flatMap((t) =>
    saved(was, t.key) || here(t.key) === t.key ? [] : [{ step: t.key, other: here(t.key) }],
  );
  // The server takes a branch only of a condition, and the form does not show it: without this it could not be saved.
  const free: { step: string; up: string }[] = [];
  const tasks = out.map((t) => {
    const plain = (up: string) => out.some((o) => o.known === up && o.kind !== "condition");
    const [off, on] = [true, false].map((is) => Object.entries(t.when ?? {}).filter(([up]) => plain(up) === is));
    if (!off?.length) return t;
    free.push(...off.filter(([up]) => t.after.includes(up)).map(([up]) => ({ step: t.key, up })));
    const rest = { ...t };
    delete rest.when;
    return on?.length ? { ...rest, when: Object.fromEntries(on) } : rest;
  });
  return { tasks, twins, added, free };
}

/** A schedule has no name, so nothing says which one a new one was before: none of theirs is left out, also where this
 *  person changed or removed one that may have been the same. The form shows them all before the next Save. Their order
 *  counts (the first one's time zone is a backfill's): it is theirs, unless it was changed here. */
function schedules<T>(v: T[], was: T[], now: T[]): T[] {
  // One changed here in its place is the one that was there, also where they moved it.
  const changed = (t: T, i: number) =>
    v.length === was.length && !among(was, t) && !among(v, was[i]) && was.findIndex((w) => same(w, was[i])) === i;
  // When theirs has it as it is here, that is the one, and not the one from before, which they may have again.
  const both = v.map((t, i) => changed(t, i) && among(now, t) && v.filter((o) => same(o, t)).length === 1);
  const old = v.map((t, i) => (changed(t, i) && !among(now, t) && among(now, was[i]) ? was[i] : undefined));
  const before = was.map((t, i) => (both[i] ? (v[i] ?? t) : t));
  const stands = v.map((t, i) => old[i] ?? t);
  const shared = (all: T[]) => all.filter((t) => among(before, t) && among(now, t) && among(stands, t));
  let out = stands.filter((t) => among(now, t) || !among(before, t));
  if (same(shared(stands), shared(before))) {
    const order = shared(now);
    const last = out.findLastIndex((t) => among(before, t));
    out = out.flatMap((t, i) => (among(before, t) ? order.splice(0, i === last ? order.length : 1) : [t]));
  }
  // Each of theirs behind the one it stands behind there.
  now.forEach((t, i) => {
    if (among(was, t) || among(out, t) || among(v, t)) return;
    out.splice(out.findLastIndex((o) => among(now.slice(0, i), o)) + 1, 0, t);
  });
  return out.map((t) => v[old.findIndex((o) => o !== undefined && same(o, t))] ?? t);
}

function parameters<T extends { name: string }>(v: T[], was: T[], now: T[]): T[] {
  const of = (all: T[], { name }: T) => all.find((p) => p.name.trim() === name.trim());
  return [
    ...v.flatMap((p) => (among(was, p) ? [of(now, p)].filter((n) => n !== undefined) : [p])),
    ...now.filter((p) => !of(was, p) && !of(v, p)),
  ];
}
