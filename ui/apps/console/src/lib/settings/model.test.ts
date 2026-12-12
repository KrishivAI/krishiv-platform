// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { parse, type SettingField, textOf } from "./model";

describe("workspace settings", () => {
  it.each<[SettingField, unknown, string]>([
    ["compute", "cmp-1", "cmp-1"],
    ["compute", null, ""],
    ["read", 10_000_000_000, "10"],
    ["read", 0, "0"],
    ["quota", 1, "0.000000001"],
    ["quota", null, ""],
    ["quota", 100_000_000_000, "100"],
    ["rows", 1_000_000, "1000000"],
  ])("%s %s is shown as '%s' and read back", (field, value, text) => {
    expect(textOf(field, value)).toBe(text);
    expect(parse(field, text)).toEqual({ ok: true, value });
  });

  it.each<[SettingField, string]>([
    ["read", ""],
    ["read", "-1"],
    ["read", "ten"],
    ["read", "1e3"],
    ["quota", "99999999999"],
    ["rows", ""],
    ["rows", "0"],
    ["rows", "1.5"],
    ["rows", "1,0,0"],
  ])("%s refuses '%s'", (field, text) => {
    expect(parse(field, text).ok).toBe(false);
  });

  it("takes a grouped count", () => {
    expect(parse("rows", "1,000,000")).toEqual({ ok: true, value: 1_000_000 });
  });
});
