// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a sign-in form says about a failed call. The console decides on the HTTP status, as TA4.2 has it for
// an unknown code: a `401` has the same words for an unknown name and a wrong password alike, a `429` names the wait
// (its `Retry-After` header). A `400` that names none of the form's fields takes the page's own words (`invalid`:
// what to do on that page); without them, the credential's.
import { ApiError } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/auth.ts";
import { PasskeyCancelled } from "./webauthn";

/**
 * Which `401` words a form shows: the password's, the one-time code's, the recovery code's or the passkey's.
 * `provider` (the start of an SSO sign-in, a public route that names no credential) has none: its `401` is the plain
 * failure.
 */
export type Credential = "password" | "code" | "recovery" | "passkey" | "provider";

/** The wait a `429` names, in whole minutes (at least 1), or undefined when the answer gives none. */
export function waitMinutes(error: ApiError): number | undefined {
  const seconds = error.retryAfterSeconds;
  return seconds !== undefined && seconds > 0 ? Math.ceil(seconds / 60) : undefined;
}

/** What a form says about a failed call: what happened, and what to do. */
export interface Problem {
  title: string;
  line?: string;
}

function refused(credential: Credential): Problem {
  switch (credential) {
    case "code":
      return { title: m.wrongCode(), line: m.wrongCodeLine() };
    case "recovery":
      return { title: m.wrongRecovery(), line: m.wrongRecoveryLine() };
    case "passkey":
      return { title: m.wrongPasskey(), line: m.otherWay() };
    case "provider":
      return { title: m.failed(), line: m.failedLine() };
    default:
      return { title: m.wrongPassword(), line: m.wrongPasswordLine() };
  }
}

/** The words for `error`; `credential` picks the `401` wording, `invalid` the page's for a `400`, `taken` for a `409`. */
export function signInProblem(
  error: unknown,
  credential: Credential = "password",
  invalid?: Problem,
  taken?: Problem,
): Problem {
  const failed = { title: m.failed(), line: m.failedLine() };
  if (error instanceof PasskeyCancelled) return { title: m.passkeyCancelled(), line: m.otherWay() };
  if (!(error instanceof ApiError)) return failed;
  switch (error.status) {
    case 401:
      return refused(credential);
    case 429: {
      const minutes = waitMinutes(error);
      return {
        title: m.rateLimited(),
        line: minutes === undefined ? m.rateLimitedLater() : m.rateLimitedWait({ count: minutes }),
      };
    }
    case 400:
      return invalid ?? (credential === "password" ? failed : refused(credential));
    case 409:
      return taken ?? failed;
    default:
      return error.status >= 500 ? { title: m.failedServer(), line: m.failedServerLine() } : failed;
  }
}

/** The same words as sentences, for a message under a field or in a dialog. */
export function signInError(error: unknown, credential?: Credential): string {
  const { title, line } = signInProblem(error, credential);
  return line ? `${title}. ${line}` : `${title}.`;
}

/** The support id to quote under the sentence, for an answer that is not the person's own mistake. */
export function supportIdOf(error: unknown): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  return [400, 401, 429].includes(error.status) ? undefined : error.supportId;
}
