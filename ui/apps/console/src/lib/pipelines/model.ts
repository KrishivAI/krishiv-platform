// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the pipeline pages decide without drawing: the files of a version, the problems the server names, and what a
// deploy still needs. The server checks everything again.
import type { components } from "#lib/api/schema.gen.ts";
import { confirmations } from "./slots.ts";

export type Pipeline = components["schemas"]["Pipeline"];
export type PipelineFile = components["schemas"]["PipelineFile"];
export type PipelineVersion = components["schemas"]["PipelineVersion"];
export type PipelinePlan = components["schemas"]["PipelinePlan"];
export type PlannedDataset = components["schemas"]["PlannedDataset"];
/** A server newer than this page may offer a third choice; it is sent back as it came. */
export type Decision = PlannedDataset["decisions"][number];
type Deploy = components["schemas"]["DeployPipeline"];

/** The file every pipeline has at its root. */
export const PROJECT_FILE = "spark-pipeline.yml";
/** The server's limits (`project.rs`). */
const MAX_PATH_BYTES = 512;
export const MAX_FILES = 1_000;

/** The project that manages the pipeline, by its id; nothing for one made in the console. */
export function managedBy(p: Pick<Pipeline, "managed_by">): string | undefined {
  return p.managed_by.startsWith("project:") ? p.managed_by.slice("project:".length) : undefined;
}

export type PathProblem = "empty" | "long" | "characters" | "segment" | "ending" | "taken";

/** Why `path` cannot be a file beside `others`; nothing when it can. */
export function pathProblem(path: string, others: readonly string[]): PathProblem | undefined {
  if (path === "") return "empty";
  if (new TextEncoder().encode(path).length > MAX_PATH_BYTES) return "long";
  // eslint-disable-next-line no-control-regex -- the server refuses control characters too
  if (/[\u0000-\u001f\u007f-\u009f\\]/.test(path)) return "characters";
  if (path.split("/").some((s) => s === "" || s === "." || s === "..")) return "segment";
  if (!/\.(sql|py|yml|yaml)$/.test(path)) return "ending";
  if (others.includes(path)) return "taken";
  return undefined;
}

/** The files by folder: those at the root first, then the folders by name. */
export function byFolder(paths: readonly string[]): { folder: string; files: { path: string; name: string }[] }[] {
  const folders = new Map<string, { path: string; name: string }[]>();
  for (const path of [...paths].sort()) {
    const cut = path.lastIndexOf("/");
    const folder = cut < 0 ? "" : path.slice(0, cut);
    const files = folders.get(folder) ?? [];
    files.push({ path, name: path.slice(cut + 1) });
    folders.set(folder, files);
  }
  return [...folders].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([folder, files]) => ({ folder, files }));
}

/** Whether both hold the same files with the same text, in any order. */
export function sameFiles(a: readonly PipelineFile[], b: readonly PipelineFile[]): boolean {
  if (a.length !== b.length) return false;
  const texts = new Map(a.map((f) => [f.path, f.content]));
  return b.every((f) => texts.get(f.path) === f.content);
}

export type FileChange = { path: string; kind: "added" | "removed" | "changed"; before: string; after: string };

/** The files that differ from `before` to `after`, by path. */
export function fileChanges(before: readonly PipelineFile[], after: readonly PipelineFile[]): FileChange[] {
  const old = new Map(before.map((f) => [f.path, f.content]));
  const now = new Map(after.map((f) => [f.path, f.content]));
  const changes: FileChange[] = [];
  for (const path of [...new Set([...old.keys(), ...now.keys()])].sort()) {
    const was = old.get(path);
    const is = now.get(path);
    if (was === is) continue;
    changes.push({
      path,
      kind: was === undefined ? "added" : is === undefined ? "removed" : "changed",
      before: was ?? "",
      after: is ?? "",
    });
  }
  return changes;
}

/** One problem of the files, as far as the server could say where it is. */
export interface Problem {
  message: string;
  file: string | undefined;
  line: number | undefined;
  column: number | undefined;
  dataset: string | undefined;
}

const text = (v: unknown) => (typeof v === "string" && v !== "" ? v : undefined);
const place = (v: unknown) => (typeof v === "number" && Number.isInteger(v) && v > 0 ? v : undefined);

/** The problems in the `details` of a refusal: `details.problems`; empty when it names none. */
export function problemsOf(details: unknown): Problem[] {
  if (typeof details !== "object" || details === null || !("problems" in details)) return [];
  if (!Array.isArray(details.problems)) return [];
  return details.problems.flatMap((entry: unknown): Problem[] => {
    if (typeof entry !== "object" || entry === null) return [];
    const p = entry as Record<string, unknown>;
    const message = text(p.message);
    if (message === undefined) return [];
    return [{ message, file: text(p.file), line: place(p.line), column: place(p.column), dataset: text(p.dataset) }];
  });
}

/** The names in the `datasets` of a refusal, given as text or as objects with a `name`; empty when it has none. */
export function datasetsOf(details: unknown): string[] {
  if (typeof details !== "object" || details === null || !("datasets" in details)) return [];
  if (!Array.isArray(details.datasets)) return [];
  return details.datasets.flatMap((entry: unknown) => {
    const name = text(typeof entry === "object" && entry !== null && "name" in entry ? entry.name : entry);
    return name === undefined ? [] : [name];
  });
}

/** The 1-based line of `key:` at the root of a YAML text; nothing when it is not there. */
export function yamlLine(content: string, key: string): number | undefined {
  const at = content.split("\n").findIndex((l) => l.startsWith(`${key}:`));
  return at < 0 ? undefined : at + 1;
}

/**
 * The problems of a refused field (`details` is a list of `{field, problem}`) that name a file: `path` or
 * `path: key`, such as `spark-pipeline.yml: storage`. With the key at the root of that file, the problem has its line.
 */
export function fieldProblems(details: unknown, files: readonly PipelineFile[]): Problem[] {
  if (!Array.isArray(details)) return [];
  return details.flatMap((entry: unknown): Problem[] => {
    if (typeof entry !== "object" || entry === null) return [];
    const { field, problem } = entry as Record<string, unknown>;
    const message = text(problem);
    if (typeof field !== "string" || message === undefined) return [];
    const file = files.find((f) => field === f.path || field.startsWith(`${f.path}: `));
    if (!file) return [];
    const key = field.slice(file.path.length + 2);
    const line = key ? yamlLine(file.content, key) : undefined;
    return [{ message, file: file.path, line, column: undefined, dataset: undefined }];
  });
}

/** The changed datasets of a plan, those that need a decision first; the order inside each group is the server's. */
export function changedDatasets(plan: PipelinePlan): PlannedDataset[] {
  const changed = plan.datasets.filter((d) => d.change !== "unchanged");
  return [...changed.filter((d) => d.decisions.length > 0), ...changed.filter((d) => d.decisions.length === 0)];
}

/** How many datasets still need a decision. */
export function undecided(plan: PipelinePlan, decisions: Readonly<Record<string, Decision>>): number {
  return plan.datasets.filter((d) => d.decisions.length > 0 && !d.decisions.includes(decisions[d.name] ?? "")).length;
}

/**
 * The body of `:deploy`: the plan the person saw, by its fingerprint, and the decisions and slots confirmed on it. The
 * server refuses the deploy when another version was saved or deployed since.
 */
export function deployBody(
  plan: PipelinePlan,
  decisions: Readonly<Record<string, Decision>>,
  overDiverged: boolean,
  ticked: Readonly<Record<string, boolean>> = {},
): Deploy {
  const confirmed = confirmations(plan.slots ?? [], ticked);
  const made = Object.fromEntries(
    plan.datasets.flatMap((d) => {
      const choice = decisions[d.name];
      return choice !== undefined && d.decisions.includes(choice) ? [[d.name, choice]] : [];
    }),
  );
  return {
    fingerprint: plan.fingerprint,
    ...(Object.keys(made).length > 0 ? { decisions: made as NonNullable<Deploy["decisions"]> } : {}),
    ...(overDiverged ? { accept_diverged: true } : {}),
    ...(confirmed.length > 0 ? { slot_confirmations: confirmed } : {}),
  };
}
