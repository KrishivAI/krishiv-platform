// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The create and edit form's values and checks: a name is a DNS label of 1 to 63 characters and not `default`; the
// idle stop is seconds or null (always on); the engine a channel or a pin; limits above 0 or empty (the engine's
// default): concurrency whole, memory in GiB and the time limit in minutes with up to 3 decimals, shown exactly
// where they can be. An edit sends, and checks, only the fields the person changed. The server checks again and
// its error class (`KRISHIV_COMPUTE_NAME_TAKEN` …) lands on the same field.
import type { components } from "#lib/api/schema.gen.ts";
import * as fm from "#lib/i18n/gen/computes-form.ts";
import type { Compute } from "./model";
import { IDLE_DEFAULT } from "./model";

export type ComputeChange = components["schemas"]["ComputeChange"];

export const CHANNELS = ["stable", "lts", "preview"] as const;
/** `default` is a new compute's only: it sends no setting. */
export type Channel = (typeof CHANNELS)[number] | "default";

export type FormValues = {
  name: string;
  size: string;
  idle: number | null;
  channel: Channel | "pin";
  pin: string;
  concurrency: string;
  memoryGib: string;
  timeLimitMin: string;
  backend: string;
};

export type FieldErrors = Partial<
  Record<"name" | "size" | "pin" | "concurrency" | "memoryGib" | "timeLimitMin", string>
>;

// computes: a DNS label that begins with a letter: 1 to 63 lower-case letters, digits and inner `-`.
const NAME = /^[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
// computes: `Version::parse`: a minor line, or an exact version with its pre-release (`0.4.0-rc.1`), which a compute of
// a pre-release install is set to.
const VERSION =
  /^\d+\.\d+(?:\.\d+(?:-(?:0|[1-9]\d*|\d*[A-Za-z-][\dA-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][\dA-Za-z-]*))*)?)?$/;
const WHOLE = /^[1-9]\d{0,5}$/;
const DECIMAL = /^\d{1,7}(?:\.\d{1,3})?$/;
const GIB = 1024 ** 3;

/** A limit field: its unit in the API's numbers, its pattern and its largest value (so the product stays a safe
 * integer: 2^20 GiB is 2^50 bytes). */
const LIMIT_FIELDS = {
  concurrency: { key: "concurrency", scale: 1, pattern: WHOLE, max: 100_000 },
  memoryGib: { key: "memory_per_query_bytes", scale: GIB, pattern: DECIMAL, max: 1_048_576 },
  timeLimitMin: { key: "time_limit_seconds", scale: 60, pattern: DECIMAL, max: 1_000_000 },
} as const;
type LimitField = keyof typeof LIMIT_FIELDS;
const LIMITS = Object.keys(LIMIT_FIELDS) as LimitField[];

/** A number in a field's unit, exact where 3 decimals hold it (1.5 GiB, 0.25 GiB, 1.5 min). */
function shown(value: number, scale: number): string {
  return String(Number((value / scale).toFixed(3)));
}

export function emptyForm(firstSize = ""): FormValues {
  return {
    name: "",
    size: firstSize,
    idle: IDLE_DEFAULT,
    channel: "default",
    pin: "",
    concurrency: "",
    memoryGib: "",
    timeLimitMin: "",
    backend: "local",
  };
}

export function formFrom(c: Compute): FormValues {
  const channel = (CHANNELS as readonly string[]).includes(c.engine_setting) ? (c.engine_setting as Channel) : "pin";
  const l = c.limits;
  return {
    name: c.name,
    size: c.size,
    idle: c.idle_timeout,
    channel,
    pin: channel === "pin" ? c.engine_setting : "",
    concurrency: l.concurrency != null ? String(l.concurrency) : "",
    memoryGib: l.memory_per_query_bytes != null ? shown(l.memory_per_query_bytes, GIB) : "",
    timeLimitMin: l.time_limit_seconds != null ? shown(l.time_limit_seconds, 60) : "",
    backend: c.backend,
  };
}

/** The field errors of a form; an empty object means it may be sent. `editing` skips the fields an edit keeps;
 * `initial` (an edit's start) skips a limit the person did not change, so a value set through the API or the CLI
 * that the form cannot write (256 MiB is 0.25 GiB; 100 s is 1.667 min) never blocks a save. */
export function validate(v: FormValues, editing: boolean, initial?: FormValues): FieldErrors {
  const e: FieldErrors = {};
  if (!editing) {
    const name = v.name.trim();
    if (name === "") e.name = fm.nameRequired();
    else if (!NAME.test(name)) e.name = fm.nameInvalid();
    else if (name === "default") e.name = fm.nameReserved();
    if (v.size === "") e.size = fm.sizeRequired();
  }
  if (v.channel === "pin" && !VERSION.test(v.pin.trim())) e.pin = fm.pinInvalid();
  for (const k of LIMITS) {
    const s = v[k].trim();
    if (s === "" || (initial && s === initial[k].trim())) continue;
    const f = LIMIT_FIELDS[k];
    const n = Number(s);
    const sent = Math.round(n * f.scale);
    // A value the API's unit cannot hold (0.01 min is 0.6 s) would read back as another number: refused.
    if (!f.pattern.test(s) || !(n > 0) || n > f.max)
      e[k] = k === "concurrency" ? fm.limitInvalid() : fm.limitInvalidDecimal();
    else if (sent < 1 || Number(shown(sent, f.scale)) !== n) e[k] = fm.limitWholeSeconds();
  }
  return e;
}

const num = (s: string, scale: number) => (s.trim() === "" ? null : Math.round(Number(s.trim()) * scale));

/** The body of `POST …/computes`. The default engine sends no setting: the server picks the version. */
export function createBody(v: FormValues): ComputeChange {
  return {
    name: v.name.trim(),
    size: v.size,
    kind: "shared",
    backend: v.backend,
    ...editable(v),
  };
}

/** The JSON merge patch of `PATCH …/computes/{c}`: only the fields the person changed against the form as it
 * opened (`formFrom(before)`), a limit only when its own field changed, so a value the form shows rounded is never
 * written back. */
export function patchBody(v: FormValues, before: Compute): ComputeChange {
  const start = formFrom(before);
  const next = editable(v);
  const patch: ComputeChange = {};
  if (next.idle_timeout !== before.idle_timeout) patch.idle_timeout = next.idle_timeout;
  if (next.engine_setting !== before.engine_setting) patch.engine_setting = next.engine_setting;
  const limits: NonNullable<ComputeChange["limits"]> = {};
  for (const k of LIMITS) {
    if (v[k].trim() === start[k].trim()) continue;
    const f = LIMIT_FIELDS[k];
    limits[f.key] = num(v[k], f.scale);
  }
  if (Object.keys(limits).length > 0) patch.limits = limits;
  return patch;
}

/** The parts of a compute an edit may change, each one field of the form (the engine is the channel or the pin). */
export const EDIT_GROUPS = ["idle", "engine", "concurrency", "memoryGib", "timeLimitMin"] as const;
export type EditGroup = (typeof EDIT_GROUPS)[number];

/** A group's value in the compute's own numbers (bytes, seconds), so 1,024 and 2,048 bytes differ though both show
 * as 0 GiB. */
function computeValue(c: Compute, g: EditGroup): string | number | null {
  switch (g) {
    case "idle":
      return c.idle_timeout;
    case "engine":
      return c.engine_setting;
    default:
      return c.limits[LIMIT_FIELDS[g].key] ?? null;
  }
}

/** A group's value as the form holds it. */
function formValue(v: FormValues, g: EditGroup): string {
  switch (g) {
    case "idle":
      return String(v.idle);
    case "engine":
      return v.channel === "pin" ? `pin:${v.pin.trim()}` : v.channel;
    default:
      return v[g].trim();
  }
}

/** The groups that differ between two reads of a compute. */
export function changedGroups(a: Compute, b: Compute): EditGroup[] {
  return EDIT_GROUPS.filter((g) => computeValue(a, g) !== computeValue(b, g));
}

/** Two reads of a compute that differ in nothing an edit changes (a start or stop moved only `generation`). */
export function sameEdit(a: Compute, b: Compute): boolean {
  return changedGroups(a, b).length === 0;
}

/** After a `412`: the form on the new read, merged three ways. */
export type Merged = {
  /** The form: the new value where only someone else changed a group, the typed one where this person did. */
  values: FormValues;
  /** Changed by both, to differing values: the typed value is kept, for the person to check. */
  both: EditGroup[];
  /** Changed only by someone else (or by both to the same value): the form now shows the new value. */
  taken: EditGroup[];
};

/** Merges what was typed (`typed`, from the form opened at `before`) with someone else's change (`fresh`). The next
 * `patchBody(values, fresh)` then sends only this person's own changes. */
export function mergeEdit(typed: FormValues, before: Compute, fresh: Compute): Merged {
  const was = formFrom(before);
  const now = formFrom(fresh);
  const values = { ...typed };
  const both: EditGroup[] = [];
  const taken: EditGroup[] = [];
  for (const g of changedGroups(before, fresh)) {
    const mine = formValue(typed, g);
    if (mine !== formValue(was, g) && mine !== formValue(now, g)) {
      both.push(g);
      continue;
    }
    taken.push(g);
    if (g === "idle") values.idle = now.idle;
    else if (g === "engine") {
      values.channel = now.channel;
      values.pin = now.pin;
    } else values[g] = now[g];
  }
  return { values, both, taken };
}

function editable(v: FormValues): Pick<ComputeChange, "idle_timeout" | "engine_setting" | "limits"> {
  return {
    idle_timeout: v.idle,
    engine_setting: v.channel === "pin" ? v.pin.trim() : v.channel === "default" ? undefined : v.channel,
    limits: {
      concurrency: num(v.concurrency, 1),
      memory_per_query_bytes: num(v.memoryGib, GIB),
      time_limit_seconds: num(v.timeLimitMin, 60),
    },
  };
}

/** The server's error classes that belong to one field; others show above the form. */
export function fieldOfError(code: string): keyof FieldErrors | null {
  switch (code) {
    case "KRISHIV_COMPUTE_NAME_TAKEN":
    case "KRISHIV_COMPUTE_NAME_RESERVED":
      return "name";
    case "KRISHIV_COMPUTE_SIZE_UNKNOWN":
    case "KRISHIV_COMPUTE_SIZE_INVALID":
    case "KRISHIV_COMPUTE_SIZE_NOT_ALLOWED":
      return "size";
    case "KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED":
    case "KRISHIV_COMPUTE_ENGINE_VERSION_UNAVAILABLE":
      return "pin";
    default:
      return null;
  }
}
