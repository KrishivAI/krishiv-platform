// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An edit put on the version someone else saved meanwhile, or the question what to do when that is not certain. Loaded
// only when a save was refused for it.
//
// Nothing is guessed. A step is known by the name it was saved with and by nothing else, so one that got another name
// is one that is gone and one that is new. What only one of the two changed is put together; where both changed the
// same part, or where a step would stand behind another one or another condition than the person who set it saw, it is
// the person who decides. Asking once too often is fine; a step that runs without its condition is not.
import * as m from "#lib/i18n/gen/jobs-rebase.ts";
import { locale } from "#lib/i18n/runtime.svelte.ts";
import { definitionOf, type JobDefinition, type JobFormValues, type TaskValues } from "./form.ts";
import type { Job } from "./model";
import { jobForm } from "./saved.ts";
import { listFrom, settleKeys } from "./steps.ts";

/** The order of the names in an object says nothing, as in `when` or a job's parameters. */
const inOrder = (x: unknown) =>
  JSON.stringify(x, (_, v: unknown) =>
    v && typeof v === "object" && !Array.isArray(v)
      ? Object.fromEntries(Object.entries(v).sort(([a], [b]) => (a < b ? -1 : 1)))
      : v,
  );
const same = (a: unknown, b: unknown) => inOrder(a) === inOrder(b);

/** Whose `part` to take, of what is typed, what it started from and what is saved now; undefined when both changed it
 *  and not to the same. */
const whose = (mine: unknown, was: unknown, now: unknown): "mine" | "theirs" | undefined =>
  same(mine, was) || same(mine, now) ? "theirs" : same(now, was) ? "mine" : undefined;

type Sent = JobDefinition["tasks"][number];
/** A step in the form and as a save sends it: blanks around a text, or a name given twice in `after`, are no change. */
type Step = { t: TaskValues; sent: Sent & { after: string[] } };
const stepsOf = (v: JobFormValues): Step[] => {
  const { tasks } = definitionOf(v);
  return v.tasks.flatMap((t, i) => {
    const sent = tasks[i];
    return sent ? [{ t, sent: { ...sent, after: [...new Set(sent.after)].sort() } }] : [];
  });
};
const byName = (all: readonly Step[], key: string | undefined) => all.find((s) => s.sent.key === key);

/** What decides whether a step runs, and so whether those behind it do. */
const gate = (s: Step | undefined) =>
  s && [s.sent.kind, s.sent.expression, s.sent.after, s.sent.when, s.sent.run_if ?? "all_succeeded"];

/** What a step does, whatever its name, when it runs and how often it is tried. */
const NOT_DOING = new Set(["key", "after", "when", "run_if", "retries", "retry_backoff_seconds", "timeout_seconds"]);
const does = (s: Step | undefined) => s && Object.entries(s.sent).filter(([part]) => !NOT_DOING.has(part));

/** The names of the steps whose values a condition or a loop's list reads. In quotes it is none, but asks no harm. */
const reads = ({ t, sent }: Step): string[] => [
  ...[...(sent.expression ?? "").matchAll(/\btasks\s*\.\s*(\w+)\s*\.\s*values\b/g)].flatMap(([, up]) => up ?? []),
  ...(sent.kind === "for_each" ? [listFrom(t.saved)?.task ?? []].flat() : []),
];

/** A step of the result: the same one here and there, where it is on that side, and whose changes it has: any, those of
 *  what decides whether it runs, those of what it does, and those that gave what it does to another name. */
type Merged = { out: Step; mine?: Step | undefined; theirs?: Step | undefined } & Record<
  "by" | "gateBy" | "doesBy" | "movedBy",
  Side[]
>;
type Side = "mine" | "theirs";

/** The steps with what each of the two changed, and the names of those that need the person. */
function steps(v: JobFormValues, before: JobFormValues, fresh: JobFormValues): { tasks: TaskValues[]; ask: string[] } {
  const [mine, was, now] = [stepsOf(v), stepsOf(before), stepsOf(fresh)];
  const sent = (all: Step[]) => all.map((s) => s.sent);
  if (same(sent(now), sent(was))) return { tasks: v.tasks, ask: [] };
  if (same(sent(mine), sent(was))) return { tasks: fresh.tasks, ask: [] };

  const ask = new Set<string>();
  const old = (s: Step) => byName(was, s.t.saved?.key);
  const all: Merged[] = [];
  for (const key of new Set([...now, ...was].map((s) => s.sent.key))) {
    const a = byName(was, key);
    const b = byName(now, key);
    const t = a && mine.find((s) => old(s) === a);
    const from = whose(t?.sent, a?.sent, b?.sent);
    // One removed here and gone there is removed, unless a step they added or changed may be it by another name.
    const moved = !t && !b && now.some((s) => [was, mine].every((o) => !same(byName(o, s.sent.key)?.sent, s.sent)));
    if (!from || moved) ask.add(t?.sent.key ?? key);
    const out = from === "mine" ? t : b;
    const changed = (of: (s: Step | undefined) => unknown): Side[] => {
      const [x, y, z] = [of(t), of(a), of(b)];
      return [...(same(x, y) ? [] : ["mine" as const]), ...(same(z, y) ? [] : ["theirs" as const])];
    };
    // The name stands for another step by now: it does what another one did, or another one does what it did.
    const renamed = (y: Step | undefined, side: Step[]) =>
      !!a &&
      !!y &&
      !same(does(y), does(a)) &&
      (was.some((s) => s !== a && same(does(s), does(y))) || side.some((s) => s !== y && same(does(s), does(a))));
    // What both made the same is no surprise to either.
    const unlike = (of: (s: Step | undefined) => unknown) => (same(of(t), of(b)) ? [] : changed(of));
    if (out)
      all.push({
        out,
        mine: t,
        theirs: b,
        by: changed((s) => s?.sent),
        gateBy: unlike(gate),
        doesBy: unlike(does),
        movedBy: unlike(does).filter((side) => (side === "mine" ? renamed(t, mine) : renamed(b, now))),
      });
  }
  for (const s of mine)
    if (!old(s)) all.push({ out: s, mine: s, by: ["mine"], gateBy: ["mine"], doesBy: ["mine"], movedBy: [] });

  const named = (key: string) => all.filter((s) => s.out.sent.key === key);
  for (const s of all) {
    const key = s.out.sent.key;
    // Two steps by one name.
    if (named(key).length > 1) ask.add(key);
    // Each step it follows is the one that whoever wrote it meant.
    for (const [side, from] of [
      ["mine", mine],
      ["theirs", now],
    ] as const) {
      if (!same(s[side]?.sent, s.out.sent)) continue;
      for (const up of s.out.sent.after) {
        const meant = byName(from, up);
        if (meant && !named(up).some((o) => o[side] === meant)) ask.add(key).add(up);
      }
    }
    // However far before it, the other one changed nothing that decides whether it runs, gave no name to another step,
    // and changed no step whose values are read on the way.
    const ahead = new Set([s]);
    // A set takes in what is added to it meanwhile.
    for (const at of ahead) for (const up of at.out.sent.after) for (const o of named(up)) ahead.add(o);
    const read = new Set([...ahead].flatMap((o) => reads(o.out)));
    for (const o of ahead) {
      const changes = [...o.gateBy, ...o.movedBy, ...(read.has(o.out.sent.key) ? o.doesBy : [])];
      if (o !== s && s.by.some((side) => changes.some((other) => other !== side))) ask.add(key).add(o.out.sent.key);
    }
  }
  return { tasks: all.map((s) => s.out.t), ask: [...ask] };
}

/** What is typed (`typed`, from the job `before`), on the version someone else saved meanwhile (`fresh`); or, when that
 *  is not certain, no `values` but the words of the button that loads theirs instead. `said` is for the person. */
export function rebase(
  typed: JobFormValues,
  before: Job,
  fresh: Job,
): { said: string; values: JobFormValues; load?: undefined } | { said: string; values?: undefined; load: string } {
  const v = structuredClone(typed);
  settleKeys(v);
  const [was, now] = [jobForm(before), jobForm(fresh)];
  const [mine, old, theirs] = [v, was, now].map(definitionOf) as [JobDefinition, JobDefinition, JobDefinition];
  const ask: string[] = [];
  const take = <T>(part: (d: JobDefinition) => unknown, here: T, there: T, name: () => string): T => {
    const from = whose(part(mine), part(old), part(theirs));
    if (!from) ask.push(name());
    return from === "theirs" ? there : here;
  };

  const name = whose(v.name.trim(), before.name, fresh.name);
  if (!name) ask.push(m.partName());
  const put = steps(v, was, now);
  ask.push(...put.ask.map((step) => m.partStep({ step })));
  // A schedule has no name, so the list is one part.
  const triggers = take((d) => d.triggers, v.triggers, now.triggers, m.partSchedules);
  const called = (all: JobFormValues, of: string) => all.parameters.filter((p) => p.name.trim() === of);
  const text = (all: JobFormValues, of: string) => called(all, of).map((p) => p.value);
  const names = (all: JobFormValues) => all.parameters.map((p) => p.name.trim());
  // As with a step: one that is gone here and there may have another name on either side.
  const other = [v, now].some((all) =>
    names(all).some((of) => of && !same(text(all, of), text(was, of)) && !same(text(v, of), text(now, of))),
  );
  for (const of of new Set(names(was)))
    if (other && !names(now).includes(of) && !names(v).includes(of)) ask.push(m.partParameter({ name: of }));
  const parameters = [...new Set([...names(now), ...names(v)])].flatMap((of) => {
    const from = whose(text(v, of), text(was, of), text(now, of));
    if (!from) ask.push(m.partParameter({ name: of }));
    return called(from === "theirs" ? now : v, of);
  });
  const values: JobFormValues = {
    name: name === "theirs" ? now.name : v.name,
    tasks: put.tasks,
    triggers,
    parameters,
    timeoutMin: take((d) => d.timeout_seconds, v.timeoutMin, now.timeoutMin, m.partTimeLimit),
    compute: take((d) => d.compute, v.compute, now.compute, m.partCompute),
  };
  // The form shows none of the rest, so only the other person can have changed it.
  if (now.saved) values.saved = now.saved;

  const current = fresh.current_version;
  return ask.length > 0
    ? { said: m.ask({ current, parts: new Intl.ListFormat(locale()).format(ask) }), load: m.load() }
    : { said: m.conflict({ current }), values };
}
