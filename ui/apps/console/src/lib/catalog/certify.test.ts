// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { certificationBody, certifyRefusal, NOTE_MAX, noteProblem, oneLine, replacementOf } from "./certify.ts";

describe("the note", () => {
  test("is sent as one line, because the server refuses line breaks", () => {
    expect(oneLine("  Checked nightly.\r\n\nBy finance.\t")).toBe("Checked nightly. By finance.");
    expect(noteProblem("a\nb")).toBeUndefined();
  });
  test("must be there, within the limit and without control characters", () => {
    expect(noteProblem(" \n ")).toBe("Give a reason.");
    expect(noteProblem("😀".repeat(NOTE_MAX))).toBeUndefined();
    expect(noteProblem("x".repeat(NOTE_MAX + 1))).toBe("Use at most 2,000 characters.");
    expect(noteProblem("a\u0007b")).toContain("cannot be saved");
  });
});

describe("the replacement", () => {
  const table = { id: "tbl_2", kind: "table" };
  test("is a table or view other than the object itself", () => {
    expect(replacementOf([{ id: "fn_1", kind: "function" }, table], "table/tbl_1")).toEqual({ ref: "table/tbl_2" });
    expect(replacementOf([table], "table/tbl_2")).toEqual({ problem: "This is the one you are deprecating." });
    expect(replacementOf([{ id: "fn_1", kind: "function" }], "table/tbl_1")).toEqual({
      problem: "Only a table or a view can be used instead.",
    });
    expect(replacementOf([], "table/tbl_1")).toEqual({ problem: "No table or view that you can see has this name." });
  });
  test("is sent only with a deprecation", () => {
    const draft = { note: "Old.\n", replacement: "main.sales.b" };
    expect(certificationBody({ ...draft, choice: "certified" }, "table/tbl_2")).toEqual({
      status: "certified",
      note: "Old.",
    });
    expect(certificationBody({ ...draft, choice: "deprecated" }, "table/tbl_2")).toEqual({
      status: "deprecated",
      note: "Old.",
      replacement: "table/tbl_2",
    });
    expect(certificationBody({ ...draft, choice: "deprecated" })).toEqual({ status: "deprecated", note: "Old." });
  });
});

test("a refusal says whether anything was saved", () => {
  const error = (status: number) => new ApiError(status, { code: "X", message: "too many" } as never);
  expect(certifyRefusal(new TypeError("network"))).toContain("may or may not be saved");
  expect(certifyRefusal(error(503))).toContain("may or may not be saved");
  expect(certifyRefusal(error(403))).toBe("Nothing was saved: you may not certify this.");
  expect(certifyRefusal(error(404))).toContain("no longer exists");
  expect(certifyRefusal(error(422))).toBe("Nothing was saved: too many");
});
