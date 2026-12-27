// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Certifying and deprecating an object: what the form checks, what it sends and what it says of a refusal.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/certify.ts";
import { CERTIFIABLE, type Certification } from "./certification.ts";

type CertificationBody = components["schemas"]["CertificationBody"];

export const NOTE_MAX = 2000;

/** `none` takes the mark off. */
export type Choice = "certified" | "deprecated" | "none";

export interface CertifyDraft {
  choice: Choice;
  note: string;
  /** The full name of what to use in place of a deprecated object. */
  replacement: string;
}
export type CertifyProblems = Partial<Record<"note" | "replacement", string>>;

/** The note as it is sent: the server takes one line, so line breaks become spaces. */
export const oneLine = (note: string): string => note.replace(/\s+/g, " ").trim();

// eslint-disable-next-line no-control-regex -- the characters the server refuses in a note
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;

export function noteProblem(note: string): string | undefined {
  const text = oneLine(note);
  if (text === "") return m.noteEmpty();
  if (Array.from(text).length > NOTE_MAX) return m.noteLong();
  return CONTROL.test(text) ? m.noteControl() : undefined;
}

/** What a name stands for, as `<kind>/<id>`, or why it cannot be the replacement of `object`. */
export function replacementOf(
  found: readonly { id: string; kind: string }[],
  object: string,
): { ref: string } | { problem: string } {
  const one = found.find((o) => CERTIFIABLE.includes(o.kind));
  if (!one) return { problem: found.length > 0 ? m.replacementKind() : m.replacementNone() };
  const ref = `${one.kind}/${one.id}`;
  return ref === object ? { problem: m.replacementItself() } : { ref };
}

export function certificationBody(draft: CertifyDraft, replacement?: string): CertificationBody {
  const note = oneLine(draft.note);
  if (draft.choice !== "deprecated") return { status: "certified", note };
  return { status: "deprecated", note, ...(replacement === undefined ? {} : { replacement }) };
}

const pathOf = (ws: string, object: string) => {
  const at = object.indexOf("/");
  return { ws, type: object.slice(0, at), id: object.slice(at + 1) };
};

export async function setCertification(ws: string, object: string, sent: CertificationBody): Promise<Certification> {
  return body(
    await api.PUT("/api/v1/w/{ws}/objects/{type}/{id}/certification", {
      params: { path: pathOf(ws, object) },
      body: sent,
    }),
  );
}

/** Takes the mark off. One that is already gone is what was asked for. */
export async function removeCertification(ws: string, object: string): Promise<void> {
  try {
    await api.DELETE("/api/v1/w/{ws}/objects/{type}/{id}/certification", { params: { path: pathOf(ws, object) } });
  } catch (error) {
    if (!(error instanceof ApiError && error.status === 404)) throw error;
  }
}

/** Why nothing was saved, or that it is not known whether it was. */
export function certifyRefusal(error: unknown): string {
  if (!(error instanceof ApiError) || error.status >= 500) return m.lostAnswer();
  if (error.status === 403) return m.mayNot();
  return error.status === 404 ? m.gone() : m.notSaved({ reason: error.message });
}
