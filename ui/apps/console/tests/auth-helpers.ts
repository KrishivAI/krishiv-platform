// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// Shared by the specs of the pages before sign-in: an answer for one call (routes added after stubApi win), a
// stand-in passkey (the browser's prompt cannot be driven), and the body a call sent.
import type { Page, Request } from "@playwright/test";

/** Answers `METHOD path` with each of `answers` in turn (the last one repeats). */
export async function answerWith(
  page: Page,
  method: string,
  path: string,
  ...answers: { status?: number; json: unknown; headers?: Record<string, string> }[]
): Promise<void> {
  let n = 0;
  await page.route(`**${path}`, async (route) => {
    if (route.request().method() !== method) return route.fallback();
    const a = answers[Math.min(n++, answers.length - 1)] ?? { json: {} };
    await route.fulfill({ status: a.status ?? 200, json: a.json, headers: a.headers });
  });
}

/** A passkey prompt that signs: navigator.credentials.get and .create answer a credential whose toJSON() is `id`. */
export async function standInPasskey(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const credential = (id: string) => ({ id, type: "public-key", toJSON: () => ({ id, type: "public-key" }) });
    Object.defineProperty(navigator, "credentials", {
      value: {
        get: async () => credential("signed-challenge"),
        create: async () => credential("new-passkey"),
      },
    });
  });
}

/** The JSON body of the first request to `path`. */
export async function bodyOf(page: Page, path: string, run: () => Promise<unknown>): Promise<unknown> {
  const [request] = await Promise.all([page.waitForRequest((r: Request) => new URL(r.url()).pathname === path), run()]);
  return request.postDataJSON();
}

export const ERROR = (code: string, details?: unknown) => ({
  error: { code, message: "refused", support_id: "4bf92f35", details },
});

/** A first enrolment's answer (`Enrolled`): the credential and the ten recovery codes. */
export const ENROLLED = (kind: "totp" | "passkey") => ({
  credential: { id: `cr-${kind}`, kind },
  recovery_codes: Array.from({ length: 10 }, (_, i) => `rc-${i}`),
});

/** `…/totp:begin`'s answer (`TotpEnrolment`). */
export const TOTP = { challenge_id: "ch-totp", secret: "JBSWY3DPEHPK3PXP", uri: "otpauth://totp/Krishiv:asha" };

/** A `passkey:begin` answer as platformd sends it: webauthn-rs's challenge response, the options under `publicKey`. */
export const CHALLENGE = (options: Record<string, unknown>) => ({
  challenge_id: "ch-passkey",
  options: { publicKey: options },
});
