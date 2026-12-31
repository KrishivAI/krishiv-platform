// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The sentence a sign-in form shows for a failed call. The console decides on the HTTP status, as TA4.2 has it for
// an unknown code: a `401` is one sentence for an unknown name and a wrong password alike, a `429` names the wait
// (its `Retry-After` header). A `400` that names none of the form's fields takes the page's own sentence (`invalid`:
// what to do on that page); without one, the credential's sentence.
import { ApiError } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/auth.ts";
import { PasskeyCancelled } from "./webauthn";

/**
 * Which `401` sentence a form shows: the password's, the one-time code's, the recovery code's or the passkey's.
 * `provider` (the start of an SSO sign-in, a public route that names no credential) has none: its `401` is the plain
 * failure.
 */
export type Credential = "password" | "code" | "recovery" | "passkey" | "provider";

/** The wait a `429` names, in whole minutes (at least 1), or undefined when the answer gives none. */
export function waitMinutes(error: ApiError): number | undefined {
  const seconds = error.retryAfterSeconds;
  return seconds !== undefined && seconds > 0 ? Math.ceil(seconds / 60) : undefined;
}

/**
 * The sentence for `error`; `credential` picks the `401` wording, `invalid` the page's sentence for a `400`, `taken` for
 * a `409`. `onlyWay`: the page offers nothing besides the passkey, so its sentences name no other way.
 */
export function signInError(
  error: unknown,
  credential: Credential = "password",
  invalid?: string,
  taken?: string,
  onlyWay = false,
): string {
  const wrongPasskey = () => (onlyWay ? m.wrongPasskeyOnly() : m.wrongPasskey());
  if (error instanceof PasskeyCancelled) return onlyWay ? m.passkeyCancelledOnly() : m.passkeyCancelled();
  if (!(error instanceof ApiError)) return m.failed();
  switch (error.status) {
    case 401:
      if (credential === "code") return m.wrongCode();
      if (credential === "recovery") return m.wrongRecovery();
      if (credential === "provider") return m.failed();
      return credential === "passkey" ? wrongPasskey() : m.wrongPassword();
    case 429: {
      const minutes = waitMinutes(error);
      return minutes === undefined ? m.rateLimitedLater() : m.rateLimited({ count: minutes });
    }
    case 400:
      if (invalid !== undefined) return invalid;
      if (credential === "code") return m.wrongCode();
      if (credential === "recovery") return m.wrongRecovery();
      return credential === "passkey" ? wrongPasskey() : m.failed();
    case 409:
      return taken ?? m.failed();
    default:
      return error.status >= 500 ? m.failedServer() : m.failed();
  }
}

/** The support id to quote under the sentence, for an answer that is not the person's own mistake. */
export function supportIdOf(error: unknown): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  return [400, 401, 429].includes(error.status) ? undefined : error.supportId;
}
