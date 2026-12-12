// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// Passkeys through the browser's own JSON forms of WebAuthn: the server sends
// PublicKeyCredential{Request,Creation}OptionsJSON and takes the credential's `toJSON()` back, so the console
// never handles the binary fields itself. A browser without those forms is told it cannot use passkeys here.

type Json = Record<string, unknown>;

/** The browser's WebAuthn class when it has the JSON forms (Chrome 129, Firefox 119, Safari 18.4). */
function api(): typeof PublicKeyCredential | undefined {
  const pkc = (globalThis as { PublicKeyCredential?: typeof PublicKeyCredential }).PublicKeyCredential;
  if (!pkc || !("parseRequestOptionsFromJSON" in pkc) || !("parseCreationOptionsFromJSON" in pkc)) return undefined;
  return navigator.credentials ? pkc : undefined;
}

/** True when this browser can sign in and enrol with a passkey. */
export function passkeysAvailable(): boolean {
  return api() !== undefined;
}

/** Thrown when the person closes the browser's passkey prompt, or the browser refuses it. */
export class PasskeyCancelled extends Error {
  constructor() {
    super("passkey cancelled");
    this.name = "PasskeyCancelled";
  }
}

async function call(run: () => Promise<Credential | null>): Promise<Json> {
  let credential: Credential | null;
  try {
    credential = await run();
  } catch (error) {
    // NotAllowedError: the prompt was closed or timed out; AbortError: another prompt replaced it.
    if (error instanceof DOMException && (error.name === "NotAllowedError" || error.name === "AbortError")) {
      throw new PasskeyCancelled();
    }
    throw error;
  }
  if (!credential || !("toJSON" in credential)) throw new PasskeyCancelled();
  return (credential as PublicKeyCredential).toJSON() as unknown as Json;
}

/**
 * The WebAuthn options inside a `passkey:begin` answer: platformd sends webauthn-rs's challenge response, the JSON
 * form wrapped as `{publicKey: …}` (with `mediation` beside it for a sign-in), and the browser's parsers take only the
 * inner object (a wrapped one fails on its missing `challenge`). A bare options object is taken as it is. The
 * server's `mediation` (`conditional`) is left out on purpose: the sign-in button wants the browser's modal prompt
 * from its click, which works with an empty `allowCredentials`; conditional (autofill) mediation is not offered.
 */
export function innerOptions(options: Json): Json {
  const inner = options["publicKey"];
  return inner !== null && typeof inner === "object" && !Array.isArray(inner) ? (inner as Json) : options;
}

/** Signs a sign-in challenge (`passkey:begin`'s options); the answer goes to `passkey:finish`. */
export async function getPasskey(options: Json): Promise<Json> {
  const pkc = api();
  if (!pkc) throw new PasskeyCancelled();
  const publicKey = pkc.parseRequestOptionsFromJSON(
    innerOptions(options) as unknown as PublicKeyCredentialRequestOptionsJSON,
  );
  return call(() => navigator.credentials.get({ publicKey }));
}

/** Makes a passkey from an enrolment's options; the answer goes to `me/credentials/passkey:finish`. */
export async function createPasskey(options: Json): Promise<Json> {
  const pkc = api();
  if (!pkc) throw new PasskeyCancelled();
  const publicKey = pkc.parseCreationOptionsFromJSON(
    innerOptions(options) as unknown as PublicKeyCredentialCreationOptionsJSON,
  );
  return call(() => navigator.credentials.create({ publicKey }));
}
