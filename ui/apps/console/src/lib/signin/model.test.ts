// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { idleChoices, idleWord, isHttps, losesAdmins, methodWord, outcomeWord, parse, textOf } from "./model.ts";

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
  it("offers the idle times in words, with the one set among them", () => {
    expect(idleChoices("720")).toEqual([60, 480, 720, 1440, 10_080]);
    expect(idleChoices("45")).toEqual([45, 60, 480, 720, 1440, 10_080]);
    expect(idleChoices("")).toHaveLength(5);
    expect([45, 60, 720, 1440, 2160].map(idleWord)).toEqual(["45 minutes", "1 hour", "12 hours", "1 day", "36 hours"]);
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
    for (const w of words.split(" ")) {
      expect(outcomeWord(w)).not.toContain("_");
      expect(outcomeWord(w)).not.toContain(`(${w})`);
    }
    expect(outcomeWord("ok")).toBe("passed");
    expect(outcomeWord("issuer_mismatch")).toContain("add the provider again");
    expect(outcomeWord("new_word")).toBe("did not pass (new_word).");
    expect(outcomeWord("constructor")).toBe("did not pass (constructor).");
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
