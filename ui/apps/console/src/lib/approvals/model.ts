// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What an agent proposed, as the Approvals pages show it: which list a proposal is in, its state in words, and its
// payload as text. The summary is the agent's own words; the operation and the payload are what an approval runs, so
// a payload this console cannot show whole and exact is never offered for approval.
import type { components } from "#lib/api/schema.gen.ts";
import { ApiError } from "#lib/api/client.ts";
import type { Tone } from "#lib/computes/state.ts";
import * as m from "#lib/i18n/gen/approvals.ts";

export type Proposal = components["schemas"]["Proposal"];
export type ProposalDetail = components["schemas"]["ProposalDetail"];
export type Payload = components["schemas"]["ProposalPayload"];

export const LISTS = ["waiting", "decided", "expired"] as const;
export type List = (typeof LISTS)[number];

/** The list the address asks for (`?list=`); what waits, when it names none this console knows. */
export const listFrom = (query: Pick<URLSearchParams, "get">): List =>
  LISTS.find((l) => l === query.get("list")) ?? "waiting";

/** The state at `now`: an open proposal past its time can no longer be approved, whether or not the server's sweep
 * has marked it yet. */
export const stateAt = (p: Pick<Proposal, "state" | "expires_at">, now: number): string =>
  p.state === "open" && Date.parse(p.expires_at) <= now ? "expired" : p.state;

export function listOf(p: Pick<Proposal, "state" | "expires_at">, now: number): List {
  const state = stateAt(p, now);
  if (state === "open") return "waiting";
  return state === "expired" ? "expired" : "decided";
}

export function listWord(list: List): string {
  if (list === "waiting") return m.listWaiting();
  return list === "decided" ? m.listDecided() : m.listExpired();
}

/** A state this console does not know is shown as the server wrote it. */
export function stateView(state: string): { word: string; tone: Tone } {
  switch (state) {
    case "open":
      return { word: m.stateOpen(), tone: "info" };
    case "approved":
      return { word: m.stateApproved(), tone: "info" };
    case "applying":
      return { word: m.stateApplying(), tone: "info" };
    case "applied":
      return { word: m.stateApplied(), tone: "ok" };
    case "failed":
      return { word: m.stateFailed(), tone: "err" };
    case "rejected":
      return { word: m.stateRejected(), tone: "plain" };
    case "withdrawn":
      return { word: m.stateWithdrawn(), tone: "plain" };
    case "expired":
      return { word: m.stateExpired(), tone: "plain" };
    default:
      return { word: state, tone: "plain" };
  }
}

/** Characters that draw nothing or turn the text around them: they could make a text read as another. */
const HIDDEN =
  /[\p{Cf}\p{Zl}\p{Zp}\u007f-\u009f\u115f\u1160\u2800\u3164\uffa0]|\u034f|[\u17b4\u17b5]|[\u180b-\u180d\u180f]|[\ufe00-\ufe0f]|[\u{e0100}-\u{e01ef}]/gu;

/** An agent's text with every hidden character written out as its `\u` escape. */
export const plainText = (text: string): string =>
  text.replace(HIDDEN, (c) =>
    Array.from({ length: c.length }, (_, i) => `\\u${c.charCodeAt(i).toString(16).padStart(4, "0")}`).join(""),
  );

/** Whether every number is one JavaScript holds exactly: a larger integer has already lost digits when it was read. */
function exact(value: unknown): boolean {
  if (typeof value === "number")
    return Number.isFinite(value) && (!Number.isInteger(value) || Number.isSafeInteger(value));
  if (value === null || typeof value !== "object") return true;
  return Object.values(value).every(exact);
}

/** The payload as text, or `undefined` when it is kept elsewhere or would be shown with other numbers than it holds. */
export function payloadText(payload: Payload): string | undefined {
  if (!("arguments" in payload) || payload.arguments === undefined || !exact(payload.arguments)) return undefined;
  return plainText(JSON.stringify(payload.arguments, null, 2));
}

/** A person's or agent's name, else its id. */
export const whoText = (who: { id: string; name?: string | null }): string => plainText(who.name || who.id);

type Outcome = Pick<Proposal, "state" | "error_class">;
const underWay = (state: string): boolean => state === "approved" || state === "applying";

/** What an approval came to, in words. The answer to the approval can come before the change is made: from then on the
 * proposal as it is read again says how it ended. One still read as open is older than the answer. */
export function approvalText(answer: Outcome, read: Outcome | undefined): { text: string; tone: "ok" | "warn" } {
  const last = underWay(answer.state) && read && read.state !== "open" ? read : answer;
  if (last.state === "failed")
    return { text: m.saidFailed({ error: last.error_class ?? m.unknownError() }), tone: "warn" };
  if (last.state === "expired") return { text: m.saidExpired(), tone: "warn" };
  return { text: last.state === "applied" ? m.saidApplied() : m.saidPending(), tone: "ok" };
}

/** Why a decision did not go through. A server failure can leave the change made or not, so it promises neither. */
export function refusalText(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 409 || error.status === 404) return m.refusedMoved();
    if (error.status === 403) return m.refusedForbidden({ message: error.message });
    if (error.status < 500 && error.status > 0) return error.message;
  }
  return m.refusedUnknown();
}
