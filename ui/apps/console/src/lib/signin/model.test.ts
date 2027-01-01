// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  idleChoices,
  idleWord,
  isHttps,
  losesAdmins,
  methodWord,
  outcomeWord,
  parse,
  secondStepLine,
  stepWord,
  textOf,
  tokenChoices,
} from "./model.ts";

describe("sign-in settings", () => {
  it("reads a number inside its range, and nothing else", () => {
    expect(parse("idle", " 60 ")).toEqual({ ok: true, value: 60 });
    expect(parse("token", "365")).toEqual({ ok: true, value: 365 });
    for (const t of ["", "14", "43201", "1.5", "-20", "1e3"]) expect(parse("idle", t).ok).toBe(false);
    expect(parse("methods", "oidc_only")).toEqual({ ok: true, value: "oidc_only" });
  });
  it("shows a value as its field's text, and a method it does not know as written", () => {
    expect(textOf(720)).toBe("720");
    expect(textOf(null)).toBe("");
    expect(methodWord("ldap_only")).toBe("ldap_only");
  });
  it("takes second steps with a passkey or an app among them, never recovery codes alone", () => {
    expect(parse("steps", "passkey,recovery")).toEqual({ ok: true, value: ["passkey", "recovery"] });
    expect(parse("steps", "totp")).toEqual({ ok: true, value: ["totp"] });
    for (const t of ["recovery", ""]) expect(parse("steps", t).ok).toBe(false);
  });
  it("shows second steps in the order offered, one it does not know last and as written", () => {
    expect(textOf(["recovery", "sms", "passkey"])).toBe("passkey,recovery,sms");
    expect(["passkey", "totp", "recovery", "sms"].map(stepWord)).toEqual([
      "Passkey",
      "Authenticator app",
      "Recovery codes",
      "sms",
    ]);
  });
  it("offers the idle times in words, with the one set among them", () => {
    expect(idleChoices("720")).toEqual([60, 480, 720, 1440, 10_080]);
    expect(idleChoices("45")).toEqual([45, 60, 480, 720, 1440, 10_080]);
    expect(idleChoices("")).toHaveLength(5);
    expect([45, 60, 720, 1440, 2160].map(idleWord)).toEqual([
      "45 minutes without use",
      "1 hour without use",
      "12 hours without use",
      "24 hours without use",
      "36 hours without use",
    ]);
    expect(idleWord(10_080)).toBe("7 days without use");
  });
  it("offers the token lifetimes with the one set among them", () => {
    expect(tokenChoices("90")).toEqual([30, 90, 365]);
    expect(tokenChoices("60")).toEqual([30, 60, 90, 365]);
    expect(tokenChoices("900")).toEqual([30, 90, 365]);
  });
  it("says what a password asks for next from the steps people may use", () => {
    expect(secondStepLine(["passkey", "totp", "recovery"])).toBe("A code from an app, or a passkey");
    expect(secondStepLine(["totp"])).toBe("A code from an app");
    expect(secondStepLine(["passkey", "recovery"])).toBe("A passkey");
    expect(secondStepLine(["sms"])).toBe("");
  });
  it("takes only an https issuer", () => {
    expect(isHttps("https://acme.okta.com")).toBe(true);
    expect(isHttps("http://acme.okta.com")).toBe(false);
    expect(isHttps("acme.okta.com")).toBe(false);
  });
  it("says every outcome of a provider's test in words, and one it does not know as written", () => {
    // The words of `word`, `probe_discovery`, `probe_keys` and the default `probe` in krishiv-platform-identity.
    const words =
      "not_checked bad_address unresolved address_refused unreachable tls_failed http_failed timeout too_large error_status not_json issuer_mismatch incomplete refused not_a_key_set no_usable_key";
    const said = (outcome: string, check = "discovery") => outcomeWord({ check, outcome });
    for (const w of words.split(" "))
      for (const check of ["discovery", "key_set"]) {
        expect(said(w, check)).not.toContain("_");
        expect(said(w, check)).not.toContain(`(${w})`);
      }
    expect(said("ok")).toBe("passed");
    expect(said("issuer_mismatch")).toContain("add the provider again");
    expect(said("new_word")).toBe("did not pass (new_word).");
    expect(said("constructor")).toBe("did not pass (constructor).");
  });
  it("sends nobody to the issuer when the address of the keys is what failed", () => {
    for (const outcome of ["bad_address", "unresolved", "too_large", "error_status"]) {
      expect(outcomeWord({ check: "discovery", outcome })).toContain("issuer");
      expect(outcomeWord({ check: "key_set", outcome })).toContain("the address of the keys");
      expect(outcomeWord({ check: "key_set", outcome })).not.toContain("issuer");
    }
  });
  it("knows the refusal that keeps an admin's way in", () => {
    const error = (status: number, code: string) => new ApiError(status, { code, message: "", support_id: "s" });
    expect(losesAdmins(error(409, "admins_would_lose_access"))).toBe(true);
    expect(losesAdmins(error(409, "conflict"))).toBe(false);
    expect(losesAdmins(new Error("x"))).toBe(false);
    const sent = new ApiError(409, {
      code: "conflict",
      class: "KRISHIV_ADMINS_WOULD_LOSE_ACCESS",
      message: "",
      support_id: "s",
    });
    expect(losesAdmins(sent)).toBe(true);
  });
});
