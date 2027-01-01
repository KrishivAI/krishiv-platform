// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What an agent proposed, as Activity and the proposal's own page show it: its state in words, how it ended, and its
// payload as text. The summary is the agent's own words; the operation and the payload are what an approval runs, so
// a payload this console cannot show whole and exact is never offered for approval.
import type { components } from "#lib/api/schema.gen.ts";
import { ApiError } from "#lib/api/client.ts";
import type { Tone } from "#lib/computes/state.ts";
import * as m from "#lib/i18n/gen/approvals.ts";

export type Proposal = components["schemas"]["Proposal"];
export type ProposalDetail = components["schemas"]["ProposalDetail"];
export type Payload = components["schemas"]["ProposalPayload"];

/** The state at `now`: an open proposal past its time can no longer be approved, whether or not the server's sweep
 * has marked it yet. */
export const stateAt = (p: Pick<Proposal, "state" | "expires_at">, now: number): string =>
  p.state === "open" && Date.parse(p.expires_at) <= now ? "expired" : p.state;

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

/** The operation as words: `update_context_item` is "update context item". */
export const operationWords = (target: string): string => plainText(target).replaceAll("_", " ");

const underWay = (state: string): boolean => state === "approved" || state === "applying";

/** The newer of the answer to a decision and the proposal as it was read. The answer can come before the change is
 * made: from then on the read says how it ended. One still read as open is older than the answer. */
export function newest<A extends Pick<Proposal, "state">, R extends Pick<Proposal, "state">>(
  answer: A | undefined,
  read: R,
): A | R {
  if (!answer) return read;
  return read.state === "open" || (underWay(read.state) && !underWay(answer.state)) ? answer : read;
}

export type Ending = {
  title: string;
  body?: string;
  icon: "check" | "err" | "hist" | "x";
  tone: "ok" | "err" | "plain";
};

/** How a proposal ended, or that its change is being made; nothing while it waits for an answer. `state` as `stateAt`
 * gives it, `me` is who reads. */
export function endingOf(
  state: string,
  by: Proposal["decided_by"] | undefined,
  me: string | undefined,
): Ending | undefined {
  const mine = by != null && by.id === me;
  const who = by?.name ? plainText(by.name) : "";
  // The server does not always say who: then only that it was answered.
  const said = (own: () => string, other: (v: { who: string }) => string, unnamed: () => string) =>
    mine ? own() : who ? other({ who }) : unnamed();
  switch (state) {
    case "open":
      return undefined;
    case "approved":
    case "applying":
      return {
        title: m.making(),
        body: said(m.youApproved, m.whoApproved, m.wasApproved),
        icon: "hist",
        tone: "plain",
      };
    case "applied":
      return { title: m.made(), body: said(m.youApproved, m.whoApproved, m.wasApproved), icon: "check", tone: "ok" };
    case "failed":
      return {
        title: m.notMade(),
        body: said(m.youApprovedRefused, m.whoApprovedRefused, m.wasApprovedRefused),
        icon: "err",
        tone: "err",
      };
    case "expired":
      return by
        ? {
            title: m.notMade(),
            body: said(m.youApprovedLate, m.whoApprovedLate, m.wasApprovedLate),
            icon: "err",
            tone: "err",
          }
        : { title: m.notMade(), body: m.nobodyAnswered(), icon: "hist", tone: "plain" };
    case "rejected":
      return { title: m.notGoing(), body: said(m.youDeclined, m.whoDeclined, m.wasDeclined), icon: "x", tone: "plain" };
    case "withdrawn":
      return { title: m.notGoing(), body: m.tookBack(), icon: "x", tone: "plain" };
    default:
      return { title: state, icon: "hist", tone: "plain" };
  }
}

/** Why an answer did not go through. A server failure can leave the change made or not, so it promises neither. */
export function refusal(error: unknown): { title: string; body: string } {
  if (error instanceof ApiError && error.status > 0 && error.status < 500) {
    if (error.status === 409 || error.status === 404) return { title: m.lateTitle(), body: m.lateBody() };
    return { title: error.status === 403 ? m.forbiddenTitle() : m.refusedTitle(), body: error.message };
  }
  return { title: m.unknownTitle(), body: m.unknownBody() };
}
