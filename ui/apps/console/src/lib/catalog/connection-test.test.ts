// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { checksOf, codeParts, verdictOf } from "./connection-test.ts";

const passed = (name: string) => ({ name, result: "passed" });
const error = (cls: string) => ({
  code: "not_ready" as const,
  class: cls,
  message: "The server's message.",
  hint: "The server's hint.",
  support_id: "s1",
});
const ended = (state: string, checks: unknown, cls?: string) =>
  ({ state, progress: { checked_from: "dataplane", checks }, ...(cls ? { error: error(cls) } : {}) }) as never;

it("reads the checks and leaves out what it cannot read", () => {
  expect(
    checksOf({
      progress: {
        checks: [
          passed("reach"),
          { name: "login", result: "failed", reason: "auth_failed", sqlstate: "28P01", fix: "", message: 4 },
          { name: "later", result: "maybe" },
          { result: "passed" },
          "no",
          null,
        ],
      },
    } as never),
  ).toEqual([
    passed("reach"),
    { name: "login", result: "failed", reason: "auth_failed", sqlstate: "28P01" },
    { name: "later", result: "maybe" },
  ]);
  for (const progress of [undefined, null, "x", {}, { checks: {} }])
    expect(checksOf({ progress } as never)).toEqual([]);
});

it("works when the server says so, with what stops only the following of changes as a note", () => {
  const note = { name: "cdc_setup", result: "failed", reason: "wal_level_not_logical", message: "No.", fix: "Set it." };
  expect(verdictOf(ended("succeeded", [passed("reach"), note]))).toEqual({ is: "works", notes: [note] });
  expect(verdictOf({ state: "succeeded" } as never)).toEqual({ is: "works", notes: [] });
});

it("says which check failed and what the ones before it prove", () => {
  const login = { name: "login", result: "failed", message: "Refused.", fix: "Check them." };
  const notRun = { name: "database", result: "not_run" };
  const failed = "KRISHIV_CONNECTION_TEST_FAILED";
  expect(verdictOf(ended("failed", [passed("reach"), passed("tls"), login, notRun], failed))).toEqual({
    is: "refused",
    check: login,
    proved: "reach",
  });
  const tables = { name: "read_tables", result: "failed", message: "No table.", fix: "Grant it." };
  expect(
    verdictOf(ended("failed", [passed("reach"), passed("login"), passed("database"), tables], failed)),
  ).toMatchObject({ check: tables, proved: "database" });
  expect(verdictOf(ended("failed", [{ name: "reach", result: "failed" }], failed))).toEqual({
    is: "refused",
    check: { name: "reach", result: "failed", message: "The server's message.", fix: "The server's hint." },
    proved: undefined,
  });
  // A failed test is a no even when its checks cannot be read.
  expect(verdictOf(ended("failed", undefined, failed))).toMatchObject({
    is: "refused",
    check: { message: "The server's message." },
  });
});

it("does not blame the database for a test that never reached it", () => {
  expect(verdictOf(undefined)).toEqual({ is: "untested", noWorker: false });
  expect(verdictOf(ended("failed", [], "KRISHIV_CONNECTION_NO_WORKER"))).toEqual({ is: "untested", noWorker: true });
  expect(verdictOf(ended("failed", [], "KRISHIV_CONNECTION_TEST_LOST"))).toEqual({ is: "untested", noWorker: false });
  expect(verdictOf({ state: "cancelled" } as never)).toEqual({ is: "untested", noWorker: false });
});

it("shows what stands between backticks as code", () => {
  expect(codeParts("Run `GRANT x` as the owner.")).toEqual([
    { code: false, text: "Run " },
    { code: true, text: "GRANT x" },
    { code: false, text: " as the owner." },
  ]);
  expect(codeParts("`a`")).toEqual([{ code: true, text: "a" }]);
  expect(codeParts("One ` only")).toEqual([{ code: false, text: "One ` only" }]);
});
