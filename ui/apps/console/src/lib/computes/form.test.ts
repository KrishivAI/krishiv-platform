// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import * as fm from "#lib/i18n/gen/computes-form.ts";
import {
  changedGroups,
  checkNew,
  fieldOfError,
  formFrom,
  mergeEdit,
  patchBody,
  refusedField,
  validate,
  type FormValues,
} from "./form";
import type { Compute } from "./model";

const GIB = 1024 ** 3;
const COMPUTE: Compute = {
  id: "c-1",
  name: "etl-m",
  kind: "shared",
  state: "running",
  start_refusal: null,
  size: "M",
  backend: "local",
  engine_setting: "stable",
  engine_version: "0.4.0",
  idle_timeout: 900,
  limits: { concurrency: 8, memory_per_query_bytes: 4 * GIB, time_limit_seconds: null },
  privileges: ["USE", "RUN", "MANAGE"],
  generation: 3,
};
const form = (v: Partial<FormValues>): FormValues => ({
  ...formFrom({ ...COMPUTE, limits: {} }),
  ...v,
});
const asked = (name: string, size = "XS") => checkNew({ name, size, idle_timeout: 1800 });

describe("the checks", () => {
  it.each(["", "Reports", "-ab", "a_b", "ab-", "1abc", "7", `a${"b".repeat(63)}`])("refuses the name %j", (name) => {
    expect(asked(name).name).toBeDefined();
  });
  it.each(["a", "ab", "a-1", `a${"b".repeat(62)}`])("takes the name %j", (name) => {
    expect(asked(name)).toEqual({});
  });
  it("keeps default for the workspace's first compute", () => {
    expect(asked("default").name).toMatch(/default/);
  });
  it("needs a size", () => {
    expect(asked("a", "").size).toBeDefined();
  });
  it("checks a pin and the limits", () => {
    expect(validate(form({ channel: "pin", pin: "0.4" }))).toEqual({});
    expect(validate(form({ channel: "pin", pin: "0.4.0" }))).toEqual({});
    expect(validate(form({ channel: "pin", pin: "latest" })).pin).toBeDefined();
    for (const pin of ["0.4.0-rc.1", "0.4.0-rc.0", "0.4.0-0a-b"])
      expect(validate(form({ channel: "pin", pin }))).toEqual({});
    for (const pin of ["0.4-rc.1", "0.4.0-", "0.4.0-rc..1", "0.4.0-rc.01"])
      expect(validate(form({ channel: "pin", pin })).pin).toBeDefined();
    expect(validate(form({ concurrency: "0" })).concurrency).toBeDefined();
    expect(validate(form({ memoryGib: "1.5", timeLimitMin: "1.5" }))).toEqual({});
    expect(validate(form({ memoryGib: "0.25" }))).toEqual({});
    expect(validate(form({ memoryGib: "1.2345" })).memoryGib).toBeDefined();
    expect(validate(form({ memoryGib: "0" })).memoryGib).toBeDefined();
    expect(validate(form({ concurrency: "1.5" })).concurrency).toBeDefined();
    // Past a safe integer once scaled (2^20 GiB is the most), and nine digits of concurrency.
    expect(validate(form({ memoryGib: "1048577" })).memoryGib).toBeDefined();
    expect(validate(form({ concurrency: "999999999" })).concurrency).toBeDefined();
    expect(validate(form({ timeLimitMin: " 30 " }))).toEqual({});
  });
});

describe("bodies", () => {
  it("reads a compute back into the form", () => {
    expect(formFrom(COMPUTE)).toMatchObject({
      channel: "stable",
      concurrency: "8",
      memoryGib: "4",
      timeLimitMin: "",
    });
    expect(formFrom({ ...COMPUTE, engine_setting: "0.4.0" })).toMatchObject({ channel: "pin", pin: "0.4.0" });
  });
  it("patches only what changed", () => {
    expect(patchBody(formFrom(COMPUTE), COMPUTE)).toEqual({});
    expect(patchBody({ ...formFrom(COMPUTE), channel: "lts" }, COMPUTE)).toEqual({ engine_setting: "lts" });
    expect(patchBody({ ...formFrom(COMPUTE), concurrency: "" }, COMPUTE)).toEqual({ limits: { concurrency: null } });
    expect(patchBody({ ...formFrom(COMPUTE), memoryGib: "1.5" }, COMPUTE)).toEqual({
      limits: { memory_per_query_bytes: 1.5 * GIB },
    });
  });

  // Limits set through the API or the CLI that the form cannot write in its units (review 9bf5ee6 finding 1).
  const ODD: Compute = {
    ...COMPUTE,
    limits: { concurrency: 8, memory_per_query_bytes: 256 * 1024 ** 2, time_limit_seconds: 100 },
  };
  it("shows a limit exactly where 3 decimals hold it", () => {
    expect(
      formFrom({ ...COMPUTE, limits: { memory_per_query_bytes: 1.5 * GIB, time_limit_seconds: 90 } }),
    ).toMatchObject({
      memoryGib: "1.5",
      timeLimitMin: "1.5",
    });
    expect(formFrom(ODD)).toMatchObject({ memoryGib: "0.25", timeLimitMin: "1.667" });
  });
  it("never writes back a limit the person did not touch", () => {
    expect(patchBody({ ...formFrom(ODD), channel: "lts" }, ODD)).toEqual({ engine_setting: "lts" });
    expect(patchBody({ ...formFrom(ODD), concurrency: "4" }, ODD)).toEqual({ limits: { concurrency: 4 } });
  });
  it("does not check a limit the person left as it was", () => {
    const start = formFrom({ ...ODD, limits: { memory_per_query_bytes: 1024, time_limit_seconds: 1 } });
    expect(start.memoryGib).toBe("0");
    expect(validate(start, start)).toEqual({});
    expect(validate({ ...start, memoryGib: "0" }).memoryGib).toBeDefined();
  });
  it("changedGroups compares only what an edit changes, in the compute's own numbers", () => {
    expect(changedGroups(COMPUTE, { ...COMPUTE, generation: 4, state: "stopped", idle_timeout: 3600 })).toEqual([]);
    expect(changedGroups(COMPUTE, { ...COMPUTE, engine_setting: "lts" })).toEqual(["engine"]);
    // 1,024 and 2,048 bytes both show as 0 GiB, and still differ.
    const small = { ...COMPUTE, limits: { ...COMPUTE.limits, memory_per_query_bytes: 1024 } };
    expect(changedGroups(small, { ...small, limits: { ...small.limits, memory_per_query_bytes: 2048 } })).toEqual([
      "memoryGib",
    ]);
  });
  it("refuses a limit its unit cannot hold, which would read back as another number", () => {
    // Each is a number with up to 3 decimals, so the message names the seconds, not the decimals.
    expect(validate(form({ timeLimitMin: "0.01" })).timeLimitMin).toBe(fm.limitWholeSeconds()); // 0.6 s
    expect(validate(form({ timeLimitMin: "1.234" })).timeLimitMin).toBe(fm.limitWholeSeconds()); // 74.04 s
    expect(validate(form({ timeLimitMin: "1.2345" })).timeLimitMin).toBe(fm.limitInvalidDecimal());
    expect(validate(form({ timeLimitMin: "1.5" }))).toEqual({});
    expect(validate(form({ timeLimitMin: "0.1" }))).toEqual({});
    expect(validate(form({ memoryGib: "0.001" }))).toEqual({});
  });
});

describe("mergeEdit (after a 412 from someone else's change)", () => {
  it("takes their value where this person did not touch the field, and keeps the typed one where they did", () => {
    const typed = { ...formFrom(COMPUTE), concurrency: "4" };
    const fresh = { ...COMPUTE, generation: 9, limits: { ...COMPUTE.limits, memory_per_query_bytes: 8 * GIB } };
    const merged = mergeEdit(typed, COMPUTE, fresh);
    expect(merged.both).toEqual([]);
    expect(merged.values).toMatchObject({ concurrency: "4", memoryGib: "8" });
    // The next save sends only this person's own change.
    expect(patchBody(merged.values, fresh)).toEqual({ limits: { concurrency: 4 } });
  });
  it("keeps the typed value of a field both changed, and names it", () => {
    const typed = { ...formFrom(COMPUTE), channel: "preview" as const, concurrency: "4" };
    const fresh = {
      ...COMPUTE,
      engine_setting: "lts",
      limits: { ...COMPUTE.limits, time_limit_seconds: 600 },
    };
    const merged = mergeEdit(typed, COMPUTE, fresh);
    expect(merged.both).toEqual(["engine"]);
    expect(merged.values).toMatchObject({ channel: "preview", concurrency: "4", timeLimitMin: "10" });
    expect(patchBody(merged.values, fresh)).toEqual({ engine_setting: "preview", limits: { concurrency: 4 } });
  });
  it("sends nothing for a field both set to the same value", () => {
    const fresh = { ...COMPUTE, limits: { ...COMPUTE.limits, concurrency: 4 } };
    const merged = mergeEdit({ ...formFrom(COMPUTE), concurrency: "4" }, COMPUTE, fresh);
    expect(merged.both).toEqual([]);
    expect(patchBody(merged.values, fresh)).toEqual({});
  });
  it("lets a save go when an untouched limit that opened below the form's precision was changed by someone else", () => {
    const before = { ...COMPUTE, limits: { ...COMPUTE.limits, memory_per_query_bytes: 1024 } };
    const fresh = { ...before, limits: { ...before.limits, memory_per_query_bytes: 2048 } };
    const merged = mergeEdit({ ...formFrom(before), concurrency: "4" }, before, fresh);
    expect(validate(merged.values, formFrom(fresh))).toEqual({});
    expect(patchBody(merged.values, fresh)).toEqual({ limits: { concurrency: 4 } });
  });
  it("puts the server's field errors on their field", () => {
    expect(fieldOfError("KRISHIV_COMPUTE_NAME_TAKEN")).toBe("name");
    expect(fieldOfError("KRISHIV_COMPUTE_SIZE_NOT_ALLOWED")).toBe("size");
    expect(fieldOfError("KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED")).toBe("pin");
    expect(fieldOfError("KRISHIV_COMPUTE_QUOTA_EXCEEDED")).toBeNull();
    // The class says it where the code is a general one.
    expect(refusedField({ code: "conflict", errorClass: "KRISHIV_COMPUTE_NAME_TAKEN" })).toBe("name");
    expect(refusedField({ code: "conflict", errorClass: "unknown" })).toBeNull();
  });
});
