// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { emptyJobForm, emptyTask } from "./form.ts";
import { partOf, partToFix } from "./part.ts";

const values = { ...emptyJobForm(), tasks: [emptyTask("a"), emptyTask("b"), emptyTask("c")] };

describe("the part of the job editor that has a problem", () => {
  it("reads the step from the pointer", () => {
    expect(partOf("/definition/tasks/12/after/0")).toBe(12);
    expect(partOf("/definition/tasks")).toBe("settings");
    expect(partOf("/name")).toBe("settings");
  });
  it("stays where the person is when that part has one", () => {
    const problems = { "/name": "x", "/definition/tasks/0/key": "x", "/definition/tasks/2/key": "x" };
    expect(partToFix(problems, values, 2)).toBe(2);
    expect(partToFix(problems, values, "settings")).toBe("settings");
  });
  it("goes to the first step with one, then to the settings", () => {
    const problems = { "/name": "x", "/definition/tasks/2/key": "x", "/definition/tasks/1/key": "x" };
    expect(partToFix(problems, values, 0)).toBe(1);
    expect(partToFix({ "/name": "x" }, values, 0)).toBe("settings");
  });
  it("goes nowhere for a problem that no field shows", () => {
    expect(partToFix({ "/definition/tasks": "x", "/definition/other": "x" }, values, 0)).toBeUndefined();
  });
});
