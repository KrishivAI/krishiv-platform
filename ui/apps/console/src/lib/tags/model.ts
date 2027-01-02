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

/** The values typed, without empty lines and the spaces around each. A line that is one of `keep` stays as it is. */
export function valuesOf(text: string, keep: readonly string[] = []): string[] {
  return text
    .split("\n")
    .map((v) => (keep.includes(v) ? v : v.trim()))
    .filter((v) => v !== "");
}

/**
 * Whether the server keeps this key for itself, as it does `krishiv.certification`. Nobody can make, change, delete or
 * put on such a tag here, so the list leaves it out. As on the server, capital and small letters count as the same.
 */
export const isReserved = (key: string): boolean => key.trim().toLowerCase().startsWith("krishiv.");

function keyProblem(typed: string): string | undefined {
  const key = typed.trim();
  if (key === "") return m.keyRequired();
  // eslint-disable-next-line no-control-regex -- the server refuses control characters in a key
  if (/[=/\u0000-\u001f\u007f-\u009f]/.test(key)) return m.keyShape();
  if (isReserved(key)) return m.keyReserved();
  return length(key) > KEY_MAX ? m.keyTooLong() : undefined;
}

function valuesProblem(values: readonly string[]): string | undefined {
  if (values.length > VALUES_MAX) return m.valuesTooMany();
  const long = values.find((v) => length(v) > VALUE_MAX);
  if (long !== undefined) return m.valueTooLong({ start: [...long].slice(0, 20).join("") });
  const twice = values.find((v, i) => values.indexOf(v) !== i);
  return twice === undefined ? undefined : m.valueTwice({ value: twice });
}

/** What is wrong with the form before it is sent; the server checks everything again. A new tag has no `opened`. */
export function problems(d: Draft, opened?: Tag): Partial<Record<Field, string>> {
  const out: Partial<Record<Field, string>> = {};
  const key = opened ? undefined : keyProblem(d.key);
  if (key) out.key = key;
  const values = valuesProblem(valuesOf(d.values, opened?.allowed_values));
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

/** With the values others added meanwhile, the tag would have more than it can: nothing was sent. */
export class TooManyValues extends Error {}

/** Someone else wrote another description since this person last saw it: nothing was sent. */
export class ChangedMeanwhile extends Error {}

/** Whether saving `change` to the tag as it is `now` would replace a description this person has not `seen`. */
export function overwrites(change: TagPatch, seen: Tag, now: Tag): boolean {
  const theirs = now.description ?? "";
  return change.description !== undefined && theirs !== (seen.description ?? "") && theirs !== change.description;
}

/**
 * Only what was changed since the tag was opened, so that a save does not undo what someone else did. `now` is the tag
 * as just read: the values put in and taken out here are applied to its list, which can hold values that came after the
 * form was opened. Undefined when nothing was changed.
 */
export function changeBody(d: Draft, opened: Tag, now: Tag = opened): TagPatch | undefined {
  const typed = valuesOf(d.values, opened.allowed_values);
  const same = (a: readonly string[], b: readonly string[]) => a.join("\n") === b.join("\n");
  const before = opened.allowed_values;
  const values =
    same(before, now.allowed_values) || same(typed, before)
      ? typed
      : [
          ...now.allowed_values.filter((v) => typed.includes(v) || !before.includes(v)),
          ...typed.filter((v) => !before.includes(v) && !now.allowed_values.includes(v)),
        ];
  const revalued = !same(typed, before) && !same(values, now.allowed_values);
  if (revalued && values.length > VALUES_MAX) throw new TooManyValues();
  const was = opened.description ?? "";
  const description = d.description === was ? was : d.description.trim();
  const change: TagPatch = {
    ...(revalued ? { allowed_values: values } : {}),
    ...(description === was ? {} : { description }),
  };
  return Object.keys(change).length > 0 ? change : undefined;
}

/** Why the server refused a new tag (`create`) or a change to one, in the page's words. */
export function refusal(error: unknown, create: boolean, key: string): string {
  if (error instanceof TooManyValues) return m.valuesTooManyNow();
  if (error instanceof ChangedMeanwhile) return m.changedMeanwhile({ key });
  // A lost answer, or a gateway's error, does not say what the server did with the request.
  if (!(error instanceof ApiError) || error.status >= 500) return m.lostAnswer();
  if (error.status === 412) return m.changedMeanwhile({ key });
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

/** A lost answer, or a gateway's error, does not say what the server did with the request. */
export const lost = (error: unknown): boolean => !(error instanceof ApiError) || error.status >= 500;

/** What the server said, and what it says can be done. */
export const reasonOf = (error: unknown): string =>
  error instanceof ApiError ? `${error.message} ${error.body?.hint ?? ""}`.trim() : "";

/** What a change would block could not be found out, so the change was not asked for. Here and not in `affected.ts`,
 *  whose words the tag's page loads only when it asks. */
export class Unasked extends Error {}
