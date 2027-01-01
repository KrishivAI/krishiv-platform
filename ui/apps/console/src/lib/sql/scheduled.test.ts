// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { KEPT, moveJob, parseJobs, storeJobs, withJob, withoutJob, type Jobs } from "./scheduled.ts";

const made = { job: "job_1", expression: "30 6 * * 1-5", ws: "ws_1" };

it("comes back as it was stored, without the new query", () => {
  expect(parseJobs(storeJobs({ "query:a": made, "": made }))).toEqual({ "query:a": made });
});

it("reads what it did not write as nothing", () => {
  for (const stored of [null, "", "no", "null", "3", '{"a":null}', '{"a":{"job":1}}'])
    expect(parseJobs(stored)).toEqual({});
});

it("follows the query to its new path, and leaves the old one free", () => {
  expect(moveJob({ "": made }, "", "query:a")).toEqual({ "query:a": made });
  expect(moveJob({ "query:a": made }, "", "query:b")).toEqual({ "query:a": made });
  expect(moveJob({ "": made }, "", "query:a", "sqry_1")).toEqual({ "query:a": { ...made, query: "sqry_1" } });
  expect(withoutJob({ "query:a": made }, "query:a")).toEqual({});
});

it("forgets the oldest past the limit", () => {
  let jobs: Jobs = {};
  for (let i = 0; i <= KEPT; i++) jobs = withJob(jobs, `query:q${String(i)}`, made);
  const kept = Object.keys(parseJobs(storeJobs(jobs)));
  expect(kept).toHaveLength(KEPT);
  expect(kept[0]).toBe("query:q1");
});
