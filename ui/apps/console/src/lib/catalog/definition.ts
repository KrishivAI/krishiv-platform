// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a view or a function is made of, read from an object's untyped `details`. The server leaves out what the
// caller may not read, so anything missing or of another shape is left out here too, never guessed.
export type Dialect = { name: string; sql: string };
export type Input = { name: string; type: string };
/** `other` is what the signature holds in a shape this page does not know, as JSON. */
export type Signature = { inputs: Input[]; returns?: string; other?: string };
/** Whose access the object's own reads use: its owner's, or that of the person who runs it. */
export type Security = "definer" | "invoker";
type Details = Record<string, unknown> | undefined;

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const text = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);

/** The fields the Definition tab shows, by kind; the Details tab leaves them out. */
const SHOWN: Record<string, readonly string[]> = {
  view: ["security", "dialects"],
  table: ["size_bytes"],
  function: ["language", "security", "signature", "body"],
};
/** Whether the kind has a Definition tab of this sort. */
export const isDefined = (kind: string): boolean => kind === "view" || kind === "function";
export const withoutShown = (kind: string, details: Details): Record<string, unknown> => {
  const shown = Object.hasOwn(SHOWN, kind) ? (SHOWN[kind] ?? []) : [];
  return Object.fromEntries(Object.entries(details ?? {}).filter(([k]) => !shown.includes(k)));
};

export const securityOf = (details: Details): Security | undefined =>
  details?.security === "definer" || details?.security === "invoker" ? details.security : undefined;

/** A view's SQL in each dialect, Spark's first; undefined for a person who may not read it. */
export function dialectsOf(details: Details): Dialect[] | undefined {
  if (!isRecord(details?.dialects)) return undefined;
  return Object.entries(details.dialects)
    .flatMap(([name, v]) => {
      const sql = text(v);
      return sql === undefined ? [] : [{ name, sql }];
    })
    .sort((a, b) => Number(b.name === "spark") - Number(a.name === "spark") || a.name.localeCompare(b.name));
}

/** A list of nothing but names with their types. One with more in it is not cut down to these two. */
const asInputs = (v: unknown): Input[] | undefined => {
  if (!Array.isArray(v)) return undefined;
  const inputs = v.flatMap((x) => {
    if (!isRecord(x) || Object.keys(x).length !== 2) return [];
    const [name, type] = [text(x.name), text(x.type)];
    return name !== undefined && type !== undefined ? [{ name, type }] : [];
  });
  return inputs.length === v.length ? inputs : undefined;
};

/** A function's inputs and what it returns; undefined for a person who may not run it. */
export function signatureOf(details: Details): Signature | undefined {
  const signature = details?.signature;
  if (signature === undefined || signature === null) return undefined;
  const parts = isRecord(signature) ? signature : { inputs: signature };
  const out: Signature = { inputs: [] };
  const other: Record<string, unknown> = {};
  for (const [key, v] of Object.entries(parts)) {
    const returns = key === "returns" ? text(v) : undefined;
    const inputs = out.inputs.length === 0 ? asInputs(v) : undefined;
    if (returns !== undefined) out.returns = returns;
    else if (inputs) out.inputs = inputs;
    else other[key] = v;
  }
  if (Object.keys(other).length > 0) out.other = JSON.stringify(isRecord(signature) ? other : signature, null, 2);
  return out;
}

export const bodyOf = (details: Details): string | undefined => text(details?.body);
export const languageOf = (details: Details): string | undefined => text(details?.language);
