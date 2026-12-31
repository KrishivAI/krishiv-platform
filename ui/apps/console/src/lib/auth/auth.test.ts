// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The sign-in helpers: where an answer leads (flow.ts), the sentence for a failed call (errors.ts: one sentence for
// an unknown name and a wrong password, the wait of a rate limit) and the typed device code (device-code.ts).
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { atOwnAddress } from "./address";
import { begin, httpsUrl, otpauthUri, SessionEnded, UnsafeAddress } from "./ceremony";
import { normalizeUserCode } from "./device-code";
import { signInError, supportIdOf, waitMinutes } from "./errors";
import { offered, stageOf } from "./flow";
import { onlySpaces, tooLong, tooShort } from "./password";
import { innerOptions, PasskeyCancelled, passkeysAvailable } from "./webauthn";

const err = (status: number, retryAfter?: number) =>
  new ApiError(status, { code: "x", message: "m", support_id: "s-1" }, retryAfter);

describe("stageOf", () => {
  it("maps each state, an unknown one to unknown (TA4a.3)", () => {
    expect(stageOf({ state: "signed_in" })).toEqual({ kind: "signed_in" });
    expect(stageOf({ state: "second_step" })).toEqual({ kind: "second_step" });
    expect(stageOf({ state: "enrol" })).toEqual({ kind: "enrol" });
    expect(stageOf({ state: "captcha" })).toEqual({ kind: "unknown" });
  });
  it("carries the steps the person may use, and none when the answer names none", () => {
    expect(stageOf({ state: "second_step", second_steps: ["totp"] })).toEqual({ kind: "second_step", steps: ["totp"] });
    expect(stageOf({ state: "second_step", second_steps: [] })).toEqual({ kind: "second_step" });
  });
  it("offers the steps named, and both when it is told none it knows", () => {
    expect(offered(["totp"])).toEqual({ app: true, passkey: false });
    expect(offered(["passkey"])).toEqual({ app: false, passkey: true });
    expect(offered(["passkey", "totp"])).toEqual({ app: true, passkey: true });
    expect(offered(undefined)).toEqual({ app: true, passkey: true });
    expect(offered(["sms" as never])).toEqual({ app: true, passkey: true });
  });
});

describe("signInError", () => {
  it("says the same for an unknown name and a wrong password", () => {
    expect(signInError(err(401))).toBe("That email and password do not match an account here.");
    expect(signInError(err(401), "code")).toBe(
      "That code did not work. Codes change every 30 seconds, so type the one your app shows now.",
    );
    expect(signInError(err(401), "recovery")).toBe(
      "That recovery code did not work. Each code works once: try another one from your list.",
    );
    expect(signInError(err(401), "passkey")).toBe("That passkey was not accepted here. Try again, or use another way.");
    expect(signInError(err(401), "provider")).toBe("That did not work. Try again.");
  });

  it("names no other way where the passkey is the only one", () => {
    const only = (error: unknown) => signInError(error, "passkey", undefined, undefined, true);
    expect(only(new PasskeyCancelled())).toBe("The passkey prompt was closed. Try again.");
    expect(only(err(401))).toBe("That passkey was not accepted here. Try again with a passkey you added to Krishiv.");
    expect(only(err(400))).toBe(only(err(401)));
  });

  it("names the wait of a rate limit in whole minutes", () => {
    expect(signInError(err(429, 61))).toBe("Too many attempts. Try again in 2 minutes.");
    expect(signInError(err(429, 30))).toBe("Too many attempts. Try again in 1 minute.");
    expect(signInError(err(429))).toBe("Too many attempts. Try again later.");
    expect(waitMinutes(err(429, 0))).toBeUndefined();
  });

  it("covers a bad field, a closed passkey prompt and anything else", () => {
    expect(signInError(err(400), "password", "The page's own sentence.")).toBe("The page's own sentence.");
    expect(signInError(err(400))).toBe("That did not work. Try again.");
    expect(signInError(err(400), "code")).toBe(signInError(err(401), "code"));
    expect(signInError(err(400), "recovery")).toBe(signInError(err(401), "recovery"));
    expect(signInError(err(400), "passkey")).toBe(signInError(err(401), "passkey"));
    expect(signInError(new PasskeyCancelled())).toBe("The passkey prompt was closed. Try again, or use another way.");
    expect(signInError(err(503))).toBe("This could not be done right now. Try again in a moment.");
    expect(signInError(err(409))).toBe("That did not work. Try again.");
    expect(signInError(err(409), "password", undefined, "Sign in instead.")).toBe("Sign in instead.");
    expect(signInError(new TypeError("network"))).toBe("That did not work. Try again.");
  });

  it("quotes the support id only when it is not the person's own mistake", () => {
    expect(supportIdOf(err(401))).toBeUndefined();
    expect(supportIdOf(err(429))).toBeUndefined();
    expect(supportIdOf(err(500))).toBe("s-1");
    expect(supportIdOf(new Error("x"))).toBeUndefined();
  });
});

describe("normalizeUserCode", () => {
  it("accepts lower case, spaces and a missing dash", () => {
    expect(normalizeUserCode("abcd efgh")).toBe("ABCD-EFGH");
    expect(normalizeUserCode("ABCDEFGH")).toBe("ABCD-EFGH");
    expect(normalizeUserCode(" wdjb-mjht ")).toBe("WDJB-MJHT");
    expect(normalizeUserCode("abc")).toBe("ABC");
    expect(normalizeUserCode("")).toBe("");
  });
});

describe("passkeysAvailable", () => {
  it("is false without the browser's JSON forms of WebAuthn", () => {
    expect(passkeysAvailable()).toBe(false);
  });
});

describe("the addresses an answer hands the browser", () => {
  it("opens a provider only over https and an app only by otpauth", () => {
    expect(httpsUrl("https://idp.example.test/authorize?state=s")).toBe("https://idp.example.test/authorize?state=s");
    // eslint-disable-next-line no-script-url -- a hostile address the test expects refused; never navigated to
    for (const bad of ["javascript:alert(1)", "http://idp.example.test/", "/login", "data:text/html,x"]) {
      expect(() => httpsUrl(bad)).toThrow(UnsafeAddress);
    }
    expect(otpauthUri("otpauth://totp/Krishiv:asha?secret=JBSW")).toBe("otpauth://totp/Krishiv:asha?secret=JBSW");
    expect(() => otpauthUri("https://evil.test/")).toThrow(UnsafeAddress);
  });
});

describe("an enrolment's :begin", () => {
  it("turns a 401 into SessionEnded", async () => {
    await expect(begin(() => Promise.reject(new ApiError(401, undefined)))).rejects.toBeInstanceOf(SessionEnded);
  });
  it("passes other failures and answers through", async () => {
    const other = new ApiError(500, undefined);
    await expect(begin(() => Promise.reject(other))).rejects.toBe(other);
    await expect(begin(() => Promise.resolve(7))).resolves.toBe(7);
  });
});

describe("the new-password floor", () => {
  it("counts characters, not UTF-16 units", () => {
    expect(tooShort("a".repeat(7))).toBe(true);
    expect(tooShort("a".repeat(8))).toBe(false);
    // Seven emoji are 14 UTF-16 units but seven characters.
    expect(tooShort("😀".repeat(7))).toBe(true);
    expect(tooShort("😀".repeat(8))).toBe(false);
  });
});

describe("the new-password ceiling", () => {
  it("counts UTF-8 bytes, as the server does", () => {
    expect(tooLong("a".repeat(1024))).toBe(false);
    expect(tooLong("a".repeat(1025))).toBe(true);
    // 256 emoji are 1,024 bytes; one more is over.
    expect(tooLong("😀".repeat(256))).toBe(false);
    expect(tooLong("😀".repeat(256) + "a")).toBe(true);
  });
});

describe("innerOptions", () => {
  it("takes the options out of webauthn-rs's `{publicKey}` answer, as platformd sends it", () => {
    const options = { challenge: "Y2g", rp: { id: "localhost", name: "Krishiv" } };
    expect(innerOptions({ publicKey: options })).toBe(options);
    expect(innerOptions({ publicKey: options, mediation: null })).toBe(options);
  });
  it("takes bare options as they are", () => {
    const options = { challenge: "Y2g", rpId: "localhost" };
    expect(innerOptions(options)).toBe(options);
    expect(innerOptions({ publicKey: null, challenge: "Y2g" })).toEqual({ publicKey: null, challenge: "Y2g" });
  });
});

describe("onlySpaces", () => {
  it("is white space of any kind and length, never an empty field", () => {
    expect(onlySpaces(" \t\u00a0\u3000")).toBe(true);
    expect(onlySpaces("")).toBe(false);
    expect(onlySpaces("   a   ")).toBe(false);
  });
});

describe("atOwnAddress", () => {
  const own = "https://console.example.com";
  it("is the same page at the console's own origin, only from another one", () => {
    expect(atOwnAddress(own, "/login?next=%2Fw", "https://10.0.0.4")).toBe(`${own}/login?next=%2Fw`);
    expect(atOwnAddress("http://localhost:8080", "/login", "http://127.0.0.1:8080")).toBe(
      "http://localhost:8080/login",
    );
    expect(atOwnAddress(own, "/login", own)).toBeUndefined();
    expect(atOwnAddress(`${own}/`, "/login", own)).toBeUndefined();
  });
  it("is nothing when the server names no address a browser can open", () => {
    for (const url of [undefined, "", "console", "data:text/html,x"]) {
      expect(atOwnAddress(url, "/login", own)).toBeUndefined();
    }
  });
});
