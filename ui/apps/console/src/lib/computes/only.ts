// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// With exactly one compute that a person may use there is nothing to choose: the forms use it and show no list.
import type { Compute } from "./model.ts";

type Usable = Pick<
  Compute,
  "name" | "kind" | "backend" | "privileges" | "start_refusal" | "engine_version" | "engine_setting"
>;

/**
 * The name the server gives a compute of kind `job` that it makes for one run: the run's id, a UUID of version 7. The
 * API does not say which run a compute was made for, so a person's is told from it by its name alone.
 */
const OF_A_RUN = /^job-[0-9a-f]{12}7[0-9a-f]{3}[89ab][0-9a-f]{15}$/;

/** A compute to choose: not one that the server made for a run or a pipeline. */
export const toChoose = (c: Pick<Compute, "kind" | "name">): boolean =>
  c.kind !== "pipeline" && !(c.kind === "job" && OF_A_RUN.test(c.name));

/** What a job may name: the server finds no compute of kind `job` for it, also not one that a person made. */
export const forJobs = <C extends Pick<Compute, "kind">>(usable: readonly C[] | undefined): C[] =>
  usable?.filter((c) => c.kind !== "job") ?? [];

/** The one compute, or undefined with none or several to choose. */
export function onlyCompute<C extends Pick<Usable, "kind" | "name">>(usable: readonly C[] | undefined): C | undefined {
  const own = usable?.filter(toChoose) ?? [];
  return own.length === 1 ? own[0] : undefined;
}

/** Whether only a person's Start brings it back: a run on a schedule waits in the queue until then. */
export const waitsForStart = (c: Pick<Compute, "start_refusal">): boolean =>
  c.start_refusal === "stopped_by_user" || c.start_refusal === "crash_loop";

/**
 * Whether the platform can run SQL on it, a panel's or a job's. Not on a registered server: the platform runs no member
 * there, which is where a statement opens its session.
 */
export const runsSql = (c: Pick<Compute, "backend">): boolean => c.backend !== "registered";

/**
 * Whether its engine is before 0.4.0, on which every SQL task fails: the running one, else the one it starts with. What
 * `lts` starts is not known before it runs, and may be that old. `stable` is also what `auto` makes its computes with:
 * a job on this compute does no worse than an automatic one.
 */
const tooOld = (c: Pick<Compute, "engine_version" | "engine_setting">): boolean =>
  /^(0\.[0-3](\.|$)|lts$)/.test(c.engine_version ?? c.engine_setting);

/** Whether a job may be put on it without asking: not on one that waits for a person, or whose engine is too old. */
export const takesJobs = (
  c: Pick<Compute, "backend" | "start_refusal" | "engine_version" | "engine_setting">,
): boolean => runsSql(c) && !waitsForStart(c) && !tooOld(c);

/**
 * Where a new job runs until the person chooses: on the only compute, else `auto`. The server's `auto` makes a compute
 * for each run and never takes a shared one. A run needs `RUN` on the compute it names, and one that takes jobs.
 */
export function newJobCompute(usable: readonly Usable[] | undefined): string {
  const only = onlyCompute(forJobs(usable));
  return only?.privileges.includes("RUN") && takesJobs(only) ? `shared:${only.name}` : "auto";
}

/** Whether two compute names, or two `shared:<name>`, are the same one: the server finds a name in any case. */
export const sameCompute = (a: string, b: string): boolean => a.toLowerCase() === b.toLowerCase();

/** What a dashboard on this compute stores: null is the compute named `default`, any other is stored by its name. */
export const boardCompute = (name: string): string | null => (sameCompute(name, "default") ? null : name);

/** Whether a dashboard that stores this runs on the compute of that name: `default` may also be stored by its name. */
export const boardRunsOn = (stored: string | null, name: string): boolean => sameCompute(stored ?? "default", name);
