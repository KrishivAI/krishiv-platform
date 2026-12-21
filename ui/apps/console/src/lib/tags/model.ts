// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Tags page's rules: what a form may send, what a refusal means, and how a tag reads in the list.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/tags.ts";

export type Tag = components["schemas"]["Tag"];
export type NewTag = components["schemas"]["NewTag"];
export type TagPatch = components["schemas"]["TagPatch"];

/** In characters, as the server counts them. */
export const KEY_MAX = 255;
export const VALUE_MAX = 255;
export const VALUES_MAX = 100;
export const DESCRIPTION_MAX = 2_000;

export interface Draft {
  key: string;
  /** One value on each line. */
  values: string;
  description: string;
}
export type Field = keyof Draft;

export function draftOf(tag?: Tag): Draft {
  return {
    key: tag?.key ?? "",
    values: (tag?.allowed_values ?? []).join("\n"),
    description: tag?.description ?? "",
  };
}

const length = (text: string) => [...text].length;

/** The values typed, without empty lines and the spaces around each. */
export function valuesOf(text: string): string[] {
  return text
    .split("\n")
    .map((v) => v.trim())
    .filter((v) => v !== "");
}

function keyProblem(typed: string): string | undefined {
  const key = typed.trim();
  if (key === "") return m.keyRequired();
  // eslint-disable-next-line no-control-regex -- the server refuses control characters in a key
  if (/[=/\u0000-\u001f\u007f-\u009f]/.test(key)) return m.keyShape();
  return length(key) > KEY_MAX ? m.keyTooLong() : undefined;
}

function valuesProblem(text: string): string | undefined {
  const values = valuesOf(text);
  if (values.length > VALUES_MAX) return m.valuesTooMany();
  const long = values.find((v) => length(v) > VALUE_MAX);
  if (long !== undefined) return m.valueTooLong({ start: [...long].slice(0, 20).join("") });
  const twice = values.find((v, i) => values.indexOf(v) !== i);
  return twice === undefined ? undefined : m.valueTwice({ value: twice });
}

/** What is wrong with the form before it is sent; the server checks everything again. */
export function problems(d: Draft, isNew: boolean): Partial<Record<Field, string>> {
  const out: Partial<Record<Field, string>> = {};
  const key = isNew ? keyProblem(d.key) : undefined;
  if (key) out.key = key;
  const values = valuesProblem(d.values);
  if (values) out.values = values;
  if (length(d.description.trim()) > DESCRIPTION_MAX) out.description = m.descriptionTooLong();
  return out;
}

export function createBody(d: Draft): NewTag {
  const values = valuesOf(d.values);
  const description = d.description.trim();
  return {
    key: d.key.trim(),
    ...(values.length > 0 ? { allowed_values: values } : {}),
    ...(description === "" ? {} : { description }),
  };
}

/**
 * Only what was changed since the tag was opened, so that a save does not undo what someone else did to the other
 * field: the API has no version to check a tag against. Undefined when nothing was.
 */
export function changeBody(d: Draft, tag: Tag): TagPatch | undefined {
  const values = valuesOf(d.values);
  const description = d.description.trim();
  const change: TagPatch = {
    ...(values.join("\n") === tag.allowed_values.join("\n") ? {} : { allowed_values: values }),
    ...(description === (tag.description ?? "") ? {} : { description }),
  };
  return Object.keys(change).length > 0 ? change : undefined;
}

/** Why the server refused a new tag (`create`) or a change to one, in the page's words. */
export function refusal(error: unknown, create: boolean, key: string): string {
  // A lost answer, or a gateway's error, does not say what the server did with the request.
  if (!(error instanceof ApiError) || error.status >= 500) return m.lostAnswer();
  if (/TAG_EXISTS$/i.test(error.code)) return m.keyTaken({ key });
  if (/TAG_VALUE_IN_USE$/i.test(error.code)) return m.valueInUse({ reason: error.message });
  if (error.status === 403) return create ? m.mayNotCreate() : m.mayNotChange({ key });
  if (error.status === 404 && !create) return m.gone({ key });
  return m.notSaved({ reason: error.message });
}

/** Why a tag was not deleted. */
export function notDeleted(error: unknown, key: string): string {
  if (!(error instanceof ApiError) || error.status >= 500) return m.deleteLost({ key });
  return error.status === 403 ? m.mayNotChange({ key }) : m.deleteFailed({ key, reason: error.message });
}

export const ownerText = (tag: Pick<Tag, "owner">): string => tag.owner.name ?? tag.owner.id;

/** Tags whose key, description or one of whose values has the words typed. */
export function matching(items: readonly Tag[], search: string): Tag[] {
  const word = search.trim().toLowerCase();
  return items.filter((t) =>
    [t.key, t.description ?? "", ...t.allowed_values].some((text) => text.toLowerCase().includes(word)),
  );
}
