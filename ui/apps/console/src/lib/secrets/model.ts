// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Secrets page's rules: what a form may send, what a refusal means, and how a secret reads in the list. No
// answer of the API holds a value, so nothing here reads one.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/secrets.ts";
import { GIT_SERVED } from "#lib/notebooks/served.ts";

export type Secret = components["schemas"]["SecretItem"];
export type SecretCreate = components["schemas"]["SecretCreate"];
export type SecretRotate = components["schemas"]["SecretRotate"];
export type Kind = "generic" | "git_credential";

export const KINDS: readonly Kind[] = ["generic", "git_credential"];
/** The kinds the form offers. Without Git nothing can use a Git sign-in: only a secret that is one already keeps it. */
export function choices(secret?: Secret): readonly Kind[] {
  return KINDS.filter((k) => k !== "git_credential" || GIT_SERVED || secret?.kind === k);
}
/** Bytes of UTF-8, as the server counts them. */
export const VALUE_MAX = 65_536;
export const COMMENT_MAX = 4_000;

/** What the form holds. `value` is the secret itself: the form empties it when it is sent and when it closes. */
export interface Draft {
  catalog: string;
  schema: string;
  name: string;
  /** Empty: a kind this console does not know, kept as it is until another is chosen. */
  kind: Kind | "";
  host: string;
  value: string;
  comment: string;
}
export type Field = keyof Draft;

export function draftOf(secret?: Secret): Draft {
  return {
    catalog: "",
    schema: secret?.schema_id ?? "",
    name: secret?.name ?? "",
    kind: secret ? (KINDS.find((k) => k === secret.kind) ?? "") : "generic",
    host: secret?.host ?? "",
    value: "",
    comment: "",
  };
}

export function hostProblem(host: string): string | undefined {
  const h = host.trim();
  if (h === "") return m.hostRequired();
  return /[/@\s\\]/.test(h) ? m.hostShape() : undefined;
}

export function commentProblem(comment: string): string | undefined {
  return [...comment.trim()].length > COMMENT_MAX ? m.commentTooLong() : undefined;
}

/** What is wrong with the form before it is sent; the server checks everything again. */
export function problems(d: Draft, isNew: boolean): Partial<Record<Field, string>> {
  const out: Partial<Record<Field, string>> = {};
  if (isNew) {
    if (d.catalog === "") out.catalog = m.catalogRequired();
    else if (d.schema === "") out.schema = m.schemaRequired();
    if (d.name.trim() === "") out.name = m.nameRequired();
    else if (d.name.includes(".")) out.name = m.nameOnePart();
    const comment = commentProblem(d.comment);
    if (comment) out.comment = comment;
  }
  if (d.kind === "git_credential") {
    const host = hostProblem(d.host);
    if (host) out.host = host;
  }
  if (d.value === "") out.value = m.valueRequired();
  else if (new TextEncoder().encode(d.value).length > VALUE_MAX) out.value = m.valueTooLong();
  return out;
}

export function createBody(d: Draft): SecretCreate {
  return {
    schema_id: d.schema,
    name: d.name.trim(),
    kind: d.kind === "" ? "generic" : d.kind,
    ...(d.kind === "git_credential" ? { host: d.host.trim() } : {}),
    value: d.value,
    ...(d.comment.trim() === "" ? {} : { comment: d.comment.trim() }),
  };
}

/** The kind is sent as the form shows it; one this console does not know is left out, and the server keeps it. */
export function rotateBody(d: Draft): SecretRotate {
  return {
    value: d.value,
    ...(d.kind === "" ? {} : { kind: d.kind }),
    ...(d.kind === "git_credential" ? { host: d.host.trim() } : {}),
  };
}

export type Doing = "create" | "replace" | "comment";

/** Why the server refused, in the page's words; `stale`: the form is based on an older version. */
export function refusal(error: unknown, doing: Doing, name: string): { text: string; stale: boolean } {
  const say = (text: string) => ({ text, stale: false });
  // A lost answer, or a gateway's error, does not say what the server did with the request.
  if (!(error instanceof ApiError) || error.status >= 500)
    return say(doing === "comment" ? m.lostComment() : m.lostAnswer());
  if (error.status === 412) return { text: m.changedMeanwhile({ name }), stale: true };
  if (error.status === 409 && doing === "create") return say(m.nameTaken({ name }));
  if (error.status === 403 && !/quota_exceeded/i.test(error.code))
    return say(doing === "create" ? m.mayNotCreate() : m.mayNotChange({ name }));
  if (error.status === 404) return say(doing === "create" ? m.schemaGone() : m.gone({ name }));
  return say(m.notSaved({ reason: error.message }));
}

/** Why a secret was not deleted. */
export function notDeleted(error: unknown, name: string): string {
  // The server says the same of a secret that is gone and of one that this person may not see any more.
  if (error instanceof ApiError && error.status === 404) return m.deleteAbsent({ name });
  if (error instanceof ApiError && error.status === 412) return m.deleteChanged({ name });
  if (error instanceof ApiError && error.status === 403) return m.mayNotChange({ name });
  if (!(error instanceof ApiError) || error.status >= 500) return m.deleteLost({ name });
  return m.deleteFailed({ name, reason: error.message });
}

/** What a secret is for, in words; a kind this console does not know keeps its name. */
export function useText(s: Pick<Secret, "kind" | "host">): string {
  if (s.kind === "generic") return m.kindGeneric();
  if (s.kind === "git_credential") return m.kindGit({ host: s.host ?? "" });
  return m.kindOther({ kind: s.kind });
}

export function kindLabel(kind: Kind): string {
  return kind === "generic" ? m.kindGeneric() : m.kindGitChoice();
}

export function matching(items: readonly Secret[], search: string): Secret[] {
  const word = search.trim().toLowerCase();
  return items.filter((s) => s.full_name.toLowerCase().includes(word));
}
