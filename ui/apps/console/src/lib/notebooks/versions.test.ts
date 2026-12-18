// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { FILE_CHANGED, isFileError, VERSION_GONE } from "./calls.ts";

const err = (code: string, cls: string) =>
  new ApiError(409, { code, class: cls, message: "x", support_id: "0".repeat(32) } as never);

describe("a restore's refusals", () => {
  it("are told apart by the catalog's class, with the generic code beside it", () => {
    expect(isFileError(err("conflict", VERSION_GONE), VERSION_GONE)).toBe(true);
    expect(isFileError(err("conflict", FILE_CHANGED), FILE_CHANGED)).toBe(true);
    expect(isFileError(err("conflict", FILE_CHANGED), VERSION_GONE)).toBe(false);
  });

  it("are also known by the name in `code`, and never from something that is not an answer", () => {
    expect(isFileError(err(VERSION_GONE, "conflict"), VERSION_GONE)).toBe(true);
    expect(isFileError(new Error(VERSION_GONE), VERSION_GONE)).toBe(false);
  });
});
