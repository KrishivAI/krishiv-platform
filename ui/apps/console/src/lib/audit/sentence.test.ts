// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { uuidOf } from "#lib/catalog/owner.ts";
import type { AuditEntry } from "./model.ts";
import { actionText, heading, iconOf, lineOf, sentence } from "./sentence.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");
const TEAM = "team_01jde6x3rgf8xsrbaebxn7q36b";
const names = new Map([
  ["usr_1", "Priya Shah"],
  [TEAM, "data-eng"],
]);
const record = (action: string, rest: object = {}) =>
  ({
    action,
    outcome: "allowed",
    principal: { id: "usr_0", name: "Asha Rao" },
    changes: [],
    ...rest,
  }) as unknown as AuditEntry;
const table = { kind: "table", id: "tbl_1", name: "main.hr.salaries" };
const say = (action: string, rest?: object) => sentence(record(action, rest), names);
const line = (action: string, rest?: object) => lineOf(record(action, rest), names, NOW);

describe("the sentence of a record", () => {
  it("is who, the verb and the thing", () => {
    expect(say("job.create", { object: { kind: "job", name: "nightly" } })).toBe("Asha Rao made the job nightly");
    expect(say("job.create")).toBe("Asha Rao made a job");
    expect(say("object.drop", { object: table })).toBe("Asha Rao deleted the table salaries");
    expect(say("compute.stop", { principal: null, object: { kind: "compute", name: "etl-m" } })).toBe(
      "Krishiv stopped the compute etl-m",
    );
  });
  it("says what was refused and what failed", () => {
    expect(say("table.read", { outcome: "denied", object: table })).toBe("Asha Rao was refused main.hr.salaries");
    expect(say("job.delete", { outcome: "denied" })).toBe("Asha Rao was not allowed to delete a job");
    expect(say("compute.start", { outcome: "failed" })).toBe("Asha Rao could not start a compute");
    expect(say("session.sign_in", { outcome: "denied", principal: null })).toBe("Someone could not sign in");
  });
  it("does not call a sign-in what only started one", () => {
    expect(say("session.sign_in")).toBe("Asha Rao signed in");
    expect(say("session.oidc_begin", { principal: null })).toBe("Someone started to sign in with single sign-on");
    expect(say("session.passkey_begin")).toBe("Asha Rao started to sign in with a passkey");
    expect(say("session.device_start")).toBe("Asha Rao started to sign in on a device");
  });
  it("names whom access, a role or a team was about, and never by an id", () => {
    expect(say("grant.create", { object: table, details: { grantee_id: uuidOf(TEAM) } })).toBe(
      "Asha Rao gave data-eng access",
    );
    expect(say("grant.delete", { details: { grantee_id: "0193dc6e-8f10-7a3d-ac2d-4ebf6a7b8dff" } })).toBe(
      "Asha Rao took access from a person",
    );
    expect(say("grant.create", { object: table, details: { grantee: TEAM } })).toBe("Asha Rao gave data-eng access");
    expect(say("team.member_add", { object: { kind: "team", name: "on-call" }, details: { principal: "usr_1" } })).toBe(
      "Asha Rao added Priya Shah to the team on-call",
    );
    expect(say("role_binding.set", { object: { kind: "principal", id: "usr_1" } })).toBe(
      "Asha Rao changed the role of Priya Shah",
    );
    expect(say("audit.search", { details: { principal: "usr_1" } })).toBe("Asha Rao looked at what Priya Shah did");
  });
  it("says what a load did: looked at a file, made a table, or added rows to one", () => {
    const volume = { kind: "volume", id: "vol_1" };
    const load = (mode: string, rest: object = {}) => ({
      object: volume,
      details: { mode, path: "/raw/pay.csv", target: "main.hr.salaries" },
      ...rest,
    });
    const preview = { object: volume, details: { mode: "preview", path: "/raw/pay.csv" } };
    expect(say("table.load", preview)).toBe("Asha Rao looked at a file in a volume");
    expect(say("table.load", { ...preview, outcome: "denied" })).toBe("Asha Rao was refused a volume");
    expect(say("table.load", load("create"))).toBe("Asha Rao made the table salaries from a file");
    expect(say("table.load", load("append"))).toBe("Asha Rao added rows from a file to the table salaries");
    expect(line("table.load", load("append"))).toBe("In main.hr");
    expect(say("table.load", load("append", { outcome: "denied" }))).toBe(
      "Asha Rao was not allowed to add rows from a file to the table salaries",
    );
    const accepted = (mode: string) => load(mode, { details: { mode, target: "main.hr.salaries", state: "accepted" } });
    expect(say("table.load", accepted("create"))).toBe("Asha Rao started to make the table salaries from a file");
    expect(say("table.load", accepted("append"))).toBe(
      "Asha Rao started to add rows from a file to the table salaries",
    );
    expect(say("table.load", { object: volume, details: { state: "accepted" } })).toBe(
      "Asha Rao started to load data from a file",
    );
    const looks = { object: volume, details: { mode: "preview", state: "accepted" } };
    expect(say("table.load", looks)).toBe("Asha Rao asked to look at a file in a volume");
    expect(heading({ outcome: "allowed", action: "table.load", details: { state: "accepted" } })).toBe("Started");
    expect(heading({ outcome: "allowed", action: "table.load", details: { state: "succeeded" } })).toBe("Done");
    // Its end has neither the table nor what was asked for.
    const ended = { object: volume, details: { state: "failed" }, outcome: "failed" };
    expect(say("table.load", ended)).toBe("Asha Rao could not load data from a file");
    expect(say("table.load", { object: volume })).toBe("Asha Rao loaded data from a file");
    expect(actionText("table.load")).toBe("Load data from a file");
  });
  it("falls back to the action's own words for one it does not know", () => {
    expect(say("robot.dance_wild")).toBe("Asha Rao: robot dance wild");
    expect(say("constructor.toString")).toBe("Asha Rao: constructor tostring");
  });
});

describe("the line under it", () => {
  it("says why, where and how often", () => {
    const refused = {
      outcome: "denied",
      object: table,
      reason_class: "NO_GRANT",
      actor: { id: "sp_1", name: "nightly-report" },
      repeat_count: 12,
    };
    expect(line("table.read", refused)).toBe("No access, through nightly-report, 12 times");
    expect(line("object.create", { object: table })).toBe("In main.hr");
    expect(line("compute.start", { outcome: "failed", reason_class: "KRISHIV_NO_CAPACITY" })).toBe("No capacity");
    expect(line("job.run")).toBe("");
  });
  it("says what access was given and until when, and what a change was", () => {
    const grant = { object: table, privilege: "READ", details: { expires_at: "2027-01-29T10:00:00Z" } };
    expect(line("grant.create", grant)).toBe("Read main.hr.salaries, until January 29, 2027");
    expect(line("workspace.rename", { changes: [{ field: "name", from: "acme-dev", to: "acme" }] })).toBe(
      "Was acme-dev",
    );
    expect(line("compute.update", { changes: [{ field: "idle_minutes" }] })).toBe("Changed: idle minutes");
  });
});

it("has a lock for a refusal, else the thing's icon", () => {
  expect(iconOf(record("table.read", { outcome: "denied" }), names)).toBe("lock");
  expect(iconOf(record("job.create"), names)).toBe("jobs");
  expect(iconOf(record("robot.dance"), names)).toBe("audit");
});

it("offers an action as something one does", () => {
  expect(actionText("job.create")).toBe("Make a job");
  expect(actionText("session.sign_in")).toBe("Sign in");
  expect(actionText("robot.dance")).toBe("Robot dance");
});
