// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { diskSize } from "./format.ts";

it("writes the size of a disk in units of a thousand", () => {
  const of = (n: number) => diskSize(n, "en-US");
  expect(of(0)).toBe("0 bytes");
  expect(of(999)).toBe("999 bytes");
  expect(of(48_234_496)).toBe("48.2 MB");
  expect(of(214_748_364_800)).toBe("215 GB");
  expect(of(4 * 1024 ** 3)).toBe("4.3 GB");
  expect(of(999_960)).toBe("1 MB");
  expect(of(2e18)).toBe("2,000 PB");
});
