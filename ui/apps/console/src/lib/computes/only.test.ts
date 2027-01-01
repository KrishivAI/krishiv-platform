// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { boardCompute, boardRunsOn, forJobs, newJobCompute, onlyCompute, sameCompute, toChoose } from "./only";

const compute = (name: string, kind = "shared", privileges = ["USE", "RUN"]) => ({
  name,
  kind,
  backend: "local",
  privileges,
  start_refusal: null,
  engine_version: "0.4.0" as string | null,
  engine_setting: "stable",
});
const OF_A_RUN = "job-0193a5b0c1d27e4f8193a5b0c1d27e4f";

describe("the only compute", () => {
  it("is the one compute a person may use", () => {
    expect(onlyCompute([compute("etl")])?.name).toBe("etl");
  });
  it.each([[undefined], [[]], [[compute("etl"), compute("bi")]]])("is none for %j", (usable) => {
    expect(onlyCompute(usable)).toBeUndefined();
  });
  it("does not count the computes made for runs and pipelines", () => {
    const made = [compute(OF_A_RUN, "job"), compute("p-1", "pipeline")];
    expect(onlyCompute([...made, compute("etl")])?.name).toBe("etl");
    expect(onlyCompute(made)).toBeUndefined();
  });
});

it("a compute of kind job that a person made is one to choose, but not for a job", () => {
  const all = [compute(OF_A_RUN, "job"), compute("mine", "job"), compute("p-1", "pipeline"), compute("etl")];
  expect(all.filter(toChoose).map((c) => c.name)).toEqual(["mine", "etl"]);
  // A random UUID is no run's id.
  expect(toChoose(compute("job-3f2b8c1e9a4d4c7ab1e25d6f708192a3", "job"))).toBe(true);
  expect(forJobs(all.filter(toChoose)).map((c) => c.name)).toEqual(["etl"]);
  expect(onlyCompute([compute("mine", "job")])?.name).toBe("mine");
  expect(newJobCompute([compute("mine", "job")])).toBe("auto");
  expect(newJobCompute([compute("mine", "job"), compute("etl")])).toBe("shared:etl");
});

describe("a new job", () => {
  it("runs on the only compute", () => {
    expect(newJobCompute([compute("etl")])).toBe("shared:etl");
  });
  it("is automatic with none, with several, and without RUN on the only one", () => {
    expect(newJobCompute(undefined)).toBe("auto");
    expect(newJobCompute([])).toBe("auto");
    expect(newJobCompute([compute("etl"), compute("bi")])).toBe("auto");
    expect(newJobCompute([compute("etl", "shared", ["USE"])])).toBe("auto");
  });
  it("does not wait on a compute that only a person's Start brings back", () => {
    expect(newJobCompute([{ ...compute("etl"), start_refusal: "stopped_by_user" }])).toBe("auto");
    expect(newJobCompute([{ ...compute("etl"), start_refusal: "crash_loop" }])).toBe("auto");
    expect(newJobCompute([{ ...compute("etl"), start_refusal: "quota" }])).toBe("shared:etl");
  });
  it.each([
    ["0.3.2", "stable", "auto"],
    [null, "0.3", "auto"],
    [null, "0.3.2", "auto"],
    ["0.4.0", "0.3.2", "shared:etl"],
    ["0.30.1", "stable", "shared:etl"],
    [null, "stable", "shared:etl"],
    [null, "lts", "auto"],
    ["0.4.2", "lts", "shared:etl"],
    ["1.0.0", "stable", "shared:etl"],
  ])("with engine %s, set to %s, is %s: SQL tasks need 0.4.0", (engine_version, engine_setting, runsOn) => {
    expect(newJobCompute([{ ...compute("etl"), engine_version, engine_setting }])).toBe(runsOn);
  });
  it.each([
    ["0.4.0", "0.3", "shared:etl"],
    ["0.3.9", "stable", "auto"],
  ])("with no engine yet, and %s to start with in place of %s, is %s", (engine_fallback, engine_setting, runsOn) => {
    const stopped = { ...compute("etl"), engine_version: null, engine_fallback, engine_setting };
    expect(newJobCompute([stopped])).toBe(runsOn);
  });
  it("is automatic when the only compute is a registered server", () => {
    expect(newJobCompute([{ ...compute("etl"), backend: "registered" }])).toBe("auto");
  });
});

it("stores a dashboard's compute by name, and the one named default as null", () => {
  expect(boardCompute("etl")).toBe("etl");
  expect(boardCompute("default")).toBeNull();
});

it("reads a dashboard that stores nothing, or the name default, as running on default", () => {
  expect(boardRunsOn(null, "default")).toBe(true);
  expect(boardRunsOn("default", "default")).toBe(true);
  expect(boardRunsOn("etl", "etl")).toBe(true);
  expect(boardRunsOn(null, "etl")).toBe(false);
  expect(boardRunsOn("etl", "default")).toBe(false);
});

it("takes a name in any case for the same compute, as the server does", () => {
  expect(sameCompute("shared:ETL", "shared:etl")).toBe(true);
  expect(sameCompute("shared:etl", "shared:bi")).toBe(false);
  expect(sameCompute("job:etl", "shared:etl")).toBe(false);
  expect(boardRunsOn("ETL", "etl")).toBe(true);
  expect(boardRunsOn(null, "Default")).toBe(true);
  expect(boardCompute("Default")).toBeNull();
});
