// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

import { describe, expect, it } from "vitest";
import { isOwner } from "./owner.ts";

const ME = "usr_3c7x15mtf09j1v4rwsm704zqxm";
const UUID = "6c3f425a-69e0-4c83-b263-99a1c04fdfb4";

describe("isOwner", () => {
  it("matches the catalog's UUID with the public id of the same person", () => {
    expect(isOwner(UUID, ME)).toBe(true);
    expect(isOwner(ME, ME)).toBe(true);
    expect(isOwner("00000000-0000-0000-0000-000000000001", "usr_00000000000000000000000001")).toBe(true);
  });

  it("does not match another person", () => {
    expect(isOwner("6c3f425a-69e0-4c83-b263-99a1c04fdfb5", ME)).toBe(false);
    expect(isOwner("usr_3c7x15mtf09j1v4rwsm704zqxn", ME)).toBe(false);
  });

  it("does not match before the person is read, or an id that is not one", () => {
    expect(isOwner(UUID, undefined)).toBe(false);
    expect(isOwner(UUID, "usr_asha")).toBe(false);
  });
});
