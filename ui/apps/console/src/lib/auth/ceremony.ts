// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The calls of a passkey ceremony and the addresses a sign-in answer hands the browser. A ceremony is `:begin` (a
// `challenge_id` and the WebAuthn options), the browser's prompt, then `:finish` with the same `challenge_id`. An
// address from an answer is opened only with the scheme it must have: `https:` for a provider's
// `authorization_url`, `otpauth:` for a one-time code app's QR address.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { createPasskey, getPasskey } from "./webauthn";

type SignIn = components["schemas"]["SignIn"];
type Enrolled = components["schemas"]["Enrolled"];

/** Thrown for an address whose scheme is not the one its field must have; the form says the call failed. */
export class UnsafeAddress extends Error {
  constructor() {
    super("unsafe address");
    this.name = "UnsafeAddress";
  }
}

function withScheme(value: string, scheme: string): string {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new UnsafeAddress();
  }
  if (url.protocol !== scheme) throw new UnsafeAddress();
  return url.href;
}

/** A provider's `authorization_url`, refused unless it is `https:`. */
export function httpsUrl(value: string): string {
  return withScheme(value, "https:");
}

/** A TOTP enrolment's `uri`, refused unless it is `otpauth:`. */
export function otpauthUri(value: string): string {
  return withScheme(value, "otpauth:");
}

/**
 * Thrown when an enrolment's `:begin` answers `401`. No challenge has been answered yet, so it can only mean there is
 * no session any more (the restricted session's window ended, or `/enrol` was opened from the history): the person
 * signs in again, which lands in the same restricted stage, not a wrong credential.
 */
export class SessionEnded extends Error {
  constructor() {
    super("session ended");
    this.name = "SessionEnded";
  }
}

/** An enrolment `:begin` call, whose `401` is {@link SessionEnded}. */
export async function begin<T>(call: () => Promise<T>): Promise<T> {
  try {
    return await call();
  } catch (e) {
    if (e instanceof ApiError && e.status === 401) throw new SessionEnded();
    throw e;
  }
}

/** Signs in (or takes the second step) with a passkey: `auth/passkey:begin`, the prompt, `auth/passkey:finish`. */
export async function signWithPasskey(): Promise<SignIn> {
  const { challenge_id, options } = body(await api.POST("/api/v1/auth/passkey:begin"));
  const credential = await getPasskey(options as Record<string, unknown>);
  return body(await api.POST("/api/v1/auth/passkey:finish", { body: { challenge_id, credential } }));
}

/** Adds a passkey as the second step: `me/credentials/passkey:begin`, the prompt, `…/passkey:finish`. */
export async function enrolPasskey(): Promise<Enrolled> {
  const { challenge_id, options } = await begin(async () =>
    body(await api.POST("/api/v1/me/credentials/passkey:begin")),
  );
  const credential = await createPasskey(options as Record<string, unknown>);
  return body(await api.POST("/api/v1/me/credentials/passkey:finish", { body: { challenge_id, credential } }));
}
