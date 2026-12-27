// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { publicId } from "./public-id.ts";

describe("publicId", () => {
  it("writes a stored UUID as the server's public id", () => {
    expect(publicId("cmp", "01a2b4e6-64f8-7445-a6c0-78d4208b3aca")).toBe("cmp_01matecs7reh2tdg3rtgg8pepa");
    expect(publicId("usr", "D14F1A12-872D-4962-9444-1ABADC83D631")).toBe("usr_6h9wd151sd95h98h0tqbe87nhh");
    expect(publicId("cmp", "00000000-0000-0000-0000-000000000000")).toBe(`cmp_${"0".repeat(26)}`);
    expect(publicId("cmp", "ffffffff-ffff-ffff-ffff-ffffffffffff")).toBe(`cmp_7${"z".repeat(25)}`);
  });

  it("leaves any other id as it is", () => {
    for (const id of ["cmp_01matecs7reh2tdg3rtgg8pepa", "cmp_1", ""]) expect(publicId("cmp", id)).toBe(id);
  });
});
