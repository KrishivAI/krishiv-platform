// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { checkRequest, isOf, newAnswers, readCheck, refusedOf, verdict } from "./source-setup.ts";

const answers = (over = {}) => ({ ...newAnswers(), tables: "orders", ...over });

describe("what a check found", () => {
  const finding = (severity: string, message: string, fix: string | null = null) => ({
    code: "c",
    severity,
    message,
    fix,
  });
  it("puts what must be fixed first and keeps the server's order within a kind", () => {
    const found = readCheck({
      passes: false,
      findings: [finding("note", "n"), finding("warn", "w"), finding("refuse", "r1", "do it"), finding("refuse", "r2")],
      add_tables: null,
    });
    expect(found?.findings.map((f) => f.message)).toEqual(["r1", "r2", "w", "n"]);
    expect(found?.findings[0]?.fix).toBe("do it");
    expect(found).not.toHaveProperty("addTables");
    expect(found && verdict(found)).toBe("The source is not ready: 2 things to fix.");
  });
  it("shows a severity it does not know and leaves the verdict to the server", () => {
    const found = readCheck({ passes: false, findings: [finding("fatal", "x")] });
    expect(found?.findings[0]?.severity).toBe("warn");
    expect(found && verdict(found)).toBe("The source is not ready.");
  });
  it("is nothing when the progress is something else", () => {
    for (const other of [undefined, null, 3, {}, { passes: "yes", findings: [] }, { passes: true }])
      expect(readCheck(other)).toBeUndefined();
  });
});

describe("whether an answer is still about what the form says", () => {
  it("is so until an answer changes, whatever was accepted of the log", () => {
    const asked = { request: checkRequest(answers(), true) };
    expect(asked.request.allow_unbounded_wal).toBe(true);
    expect(isOf(asked, answers())).toBe(true);
    expect(isOf(asked, answers({ tables: "orders\nlines" }))).toBe(false);
    expect(isOf(asked, answers({ service: "other" }))).toBe(false);
  });
  it("says an error on a field until that field is changed", () => {
    const error = new ApiError(400, {
      code: "invalid_request",
      message: "No.",
      support_id: "s",
      details: [{ field: "publication_name", problem: "is too long" }],
    });
    const sent = checkRequest(answers({ publicationName: "x" }), false);
    expect(refusedOf(error, sent, sent)).toEqual({ publication_name: "is too long" });
    expect(refusedOf(error, sent, checkRequest(answers({ publicationName: "x", tables: "a" }), false))).toEqual({
      publication_name: "is too long",
    });
    expect(refusedOf(error, sent, checkRequest(answers(), false))).toEqual({});
    expect(refusedOf(error, undefined, sent)).toEqual({});
  });
});
