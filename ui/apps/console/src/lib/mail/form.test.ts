// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  keepsPassword,
  liveProblems,
  placeOf,
  problemsOf,
  refusedFields,
  samePlace,
  savedValues,
  toSend,
} from "./form.ts";
import type { MailServer } from "./query.ts";

const SAVED: MailServer = {
  host: "smtp.example.com",
  port: 587,
  encryption: "starttls",
  username: "krishiv",
  has_password: true,
  from_address: "krishiv@example.com",
  from_name: "",
  version: 2,
  set_at: "2026-11-20T10:00:00Z",
};
const now = savedValues(SAVED);
const names = (p: object) => Object.keys(p).sort();

describe("the mail server's form", () => {
  it("has nothing to say about a saved server, and never shows its password", () => {
    expect(problemsOf(SAVED, now)).toEqual({});
    expect(now.password).toBe("");
    expect(toSend(now)).not.toHaveProperty("password");
  });
  it("asks for the password again with another host, port or user name only", () => {
    for (const other of [{ host: "smtp.example.org" }, { port: "465" }, { username: "other" }])
      expect(names(liveProblems(SAVED, { ...now, ...other }))).toEqual(["password"]);
    expect(keepsPassword(SAVED, { ...now, host: "smtp.example.org", password: "typed" })).toBe(false);
    expect(keepsPassword(SAVED, now)).toBe(true);
    expect(keepsPassword(null, now)).toBe(false);
    for (const same of [{ host: " SMTP.example.com. " }, { from_address: "data@example.com" }, { encryption: "tls" }])
      expect(liveProblems(SAVED, { ...now, ...same })).toEqual({});
    expect(liveProblems(SAVED, { ...now, host: "smtp.example.org", password: "typed" })).toEqual({});
  });
  it("holds a typed password to its host, port and user name", () => {
    for (const other of [{ host: "smtp.example.org" }, { port: "465" }, { username: "other" }])
      expect(samePlace(placeOf(now), { ...now, ...other })).toBe(false);
    expect(samePlace(placeOf(now), savedValues(null))).toBe(false);
    for (const same of [{ host: "SMTP.example.com." }, { from_address: "data@example.com" }, { encryption: "tls" }])
      expect(samePlace(placeOf(now), { ...now, ...same })).toBe(true);
  });
  it("says what the saved password belongs to", () => {
    expect(liveProblems(SAVED, { ...now, port: "465" }).password).toContain("smtp.example.com:587");
    expect(liveProblems(SAVED, { ...now, username: "other" }).password).toContain("krishiv");
  });
  it("takes no user name as no password, and refuses a password alone", () => {
    const open = { ...now, username: "", encryption: "none" };
    expect(problemsOf(SAVED, open)).toEqual({});
    expect(toSend({ ...open, password: "typed" })).not.toHaveProperty("password");
    expect(names(problemsOf(SAVED, { ...open, password: "typed" }))).toEqual(["username"]);
  });
  it("refuses a password in the clear", () => {
    expect(names(liveProblems(SAVED, { ...now, encryption: "none" }))).toEqual(["encryption"]);
  });
  it("names all that a new server lacks", () => {
    const empty = savedValues(null);
    expect(names(problemsOf(null, empty))).toEqual(["from_address", "host"]);
    expect(names(problemsOf(null, { ...empty, host: "h", from_address: "a@b.c", username: "u" }))).toEqual([
      "password",
    ]);
    for (const from_address of ["a", "@b.c", "a@", "a b@c.d"])
      expect(problemsOf(SAVED, { ...now, from_address })).toHaveProperty("from_address");
  });
  it("puts a refusal at the fields it names, and nowhere else", () => {
    const refusal = (details: unknown) =>
      new ApiError(400, { code: "invalid_request", message: "no", support_id: "s-1", details } as never);
    const at = (details: unknown) => refusedFields(refusal(details), now);
    expect(
      names(at([{ field: "host", problem: "p" }, { field: "else", problem: "p" }, null, { field: "port" }])),
    ).toEqual(["host"]);
    expect(at([{ field: "username", problem: "must be shorter" }]).username).toContain("must be shorter");
    expect(at({ field: "host" })).toEqual({});
  });
});
