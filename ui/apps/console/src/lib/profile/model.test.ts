// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { type Credential, isLastSecondStep, type Session, sortCredentials, sortSessions } from "./model";

const cred = (id: string, kind: string, created_at = "2026-11-01T00:00:00Z"): Credential =>
  ({ id, kind, created_at }) as Credential;

const ses = (id: string, current: boolean, last_seen_at: string): Session => ({
  id,
  current,
  last_seen_at,
  client: "Firefox",
  address: "10.0.0.1",
  created_at: "2026-11-01T00:00:00Z",
  expires_at: "2026-12-01T00:00:00Z",
});

const apiError = (status: number, code: string) => new ApiError(status, { code, message: "m", support_id: "s" });

describe("sortCredentials", () => {
  it("puts each kind in its section, passkeys oldest first, and leaves an unknown kind out", () => {
    const out = sortCredentials([
      cred("cred_b", "passkey", "2026-11-03T00:00:00Z"),
      cred("cred_p", "password"),
      cred("cred_t", "totp"),
      cred("cred_r", "recovery"),
      cred("cred_a", "passkey", "2026-11-02T00:00:00Z"),
      cred("cred_x", "security_key"),
    ]);
    expect(out.password?.id).toBe("cred_p");
    expect(out.totp?.id).toBe("cred_t");
    expect(out.recovery?.id).toBe("cred_r");
    expect(out.passkeys.map((c) => c.id)).toEqual(["cred_a", "cred_b"]);
  });

  it("orders passkeys of one time by id", () => {
    const out = sortCredentials([cred("cred_2", "passkey"), cred("cred_1", "passkey")]);
    expect(out.passkeys.map((c) => c.id)).toEqual(["cred_1", "cred_2"]);
  });

  it("has nothing for no credentials", () => {
    expect(sortCredentials([])).toEqual({ password: undefined, totp: undefined, recovery: undefined, passkeys: [] });
  });
});

describe("sortSessions", () => {
  it("puts this browser's first, then the most recently active", () => {
    const out = sortSessions([
      ses("ses_a", false, "2026-11-28T00:00:00Z"),
      ses("ses_b", false, "2026-11-29T00:00:00Z"),
      ses("ses_c", true, "2026-11-20T00:00:00Z"),
    ]);
    expect(out.map((s) => s.id)).toEqual(["ses_c", "ses_b", "ses_a"]);
  });

  it("compares times as instants, whatever their offset", () => {
    const out = sortSessions([
      ses("ses_a", false, "2026-11-29T00:30:00+02:00"),
      ses("ses_b", false, "2026-11-28T23:00:00Z"),
    ]);
    expect(out.map((s) => s.id)).toEqual(["ses_b", "ses_a"]);
  });
});

describe("isLastSecondStep", () => {
  it("is the 409 last_second_step, with or without the prefix", () => {
    expect(isLastSecondStep(apiError(409, "last_second_step"))).toBe(true);
    expect(isLastSecondStep(apiError(409, "KRISHIV_LAST_SECOND_STEP"))).toBe(true);
    expect(isLastSecondStep(apiError(400, "last_second_step"))).toBe(false);
    expect(isLastSecondStep(apiError(409, "conflict"))).toBe(false);
    expect(isLastSecondStep(new Error("last_second_step"))).toBe(false);
  });
  it("reads the class the server sends with the code conflict", () => {
    const sent = new ApiError(409, {
      code: "conflict",
      class: "KRISHIV_LAST_SECOND_STEP",
      message: "m",
      support_id: "s",
    });
    expect(isLastSecondStep(sent)).toBe(true);
  });
});
