// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { parse, type SettingField, textOf } from "./model";

describe("workspace settings", () => {
  it.each<[SettingField, unknown, string]>([
    ["compute", "cmp-1", "cmp-1"],
    ["compute", null, ""],
    ["quota", 10_000_000_000, "10"],
    ["quota", 0, "0"],
    ["quota", 1, "0.000000001"],
    ["quota", null, ""],
    ["quota", 100_000_000_000, "100"],
  ])("%s %s is shown as '%s' and read back", (field, value, text) => {
    expect(textOf(field, value)).toBe(text);
    expect(parse(field, text)).toEqual({ ok: true, value });
  });

  it.each<[SettingField, string]>([
    ["quota", "-1"],
    ["quota", "ten"],
    ["quota", "1e3"],
    ["quota", "1,000"],
    ["quota", "99999999999"],
  ])("%s refuses '%s'", (field, text) => {
    expect(parse(field, text).ok).toBe(false);
  });
});
