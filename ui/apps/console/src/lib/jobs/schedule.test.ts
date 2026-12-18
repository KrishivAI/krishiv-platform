// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { otherTriggers, type Job, type JobFire } from "./model.ts";
import { hourIn, WEEK_DAYS, weekBounds, weekHours, weekOf } from "./schedule.ts";

const fire = (trigger: string, fire_time: string, extra: Partial<JobFire> = {}): JobFire => ({
  job_id: `job_${trigger}`,
  job_name: trigger,
  trigger_id: trigger,
  time_zone: "UTC",
  overlap_policy: "skip",
  paused: false,
  dst: "none",
  fire_time,
  local_time: fire_time.replace("Z", "+00:00"),
  ...extra,
});
const at = (s: string) => Date.parse(s);
/** Berlin's midnights around 25 October 2026, the day its clocks go back: 25 hours long. */
const BERLIN = [at("2026-10-23T22:00:00Z"), at("2026-10-24T22:00:00Z"), at("2026-10-25T23:00:00Z")];

describe("the week", () => {
  it("has seven days, from the zone's own midnight", () => {
    const bounds = weekBounds(at("2026-11-28T20:30:00Z"), "Asia/Kolkata"); // 29 November there already
    expect(bounds).toHaveLength(WEEK_DAYS + 1);
    expect(bounds[0]).toBe(at("2026-11-28T18:30:00Z"));
    expect(bounds[7]).toBe(at("2026-12-05T18:30:00Z"));
    expect(hourIn("Asia/Kolkata")("2026-11-28T18:30:00Z")).toBe(0);
  });

  it("has a longer and a shorter day where the clocks change, also at midnight", () => {
    expect(weekBounds(at("2026-10-24T10:00:00Z"), "Europe/Berlin").slice(0, 3)).toEqual(BERLIN);
    // Cairo skips the midnight of 24 April 2026: that day starts at 01:00, which is 22:00 UTC, and has 23 hours.
    const cairo = weekBounds(at("2026-04-23T10:00:00Z"), "Africa/Cairo");
    expect(cairo.slice(1, 3)).toEqual([at("2026-04-23T22:00:00Z"), at("2026-04-24T21:00:00Z")]);
    expect(hourIn("Africa/Cairo")("2026-04-23T22:00:00Z")).toBe(1);
  });

  it("puts a fire in the day that holds it, the day's end not in it, and leaves past ones out", () => {
    const fires = ["2026-10-24T08:00:00Z", "2026-10-24T21:59:00Z", "2026-10-24T22:00:00Z"].map((t, i) =>
      fire(`t${i}`, t),
    );
    const days = weekOf(fires, BERLIN, at("2026-10-24T09:00:00Z"), false);
    expect(days.map((d) => d.planned.map((p) => p.key))).toEqual([["t1"], ["t2"]]);
  });

  it("folds one trigger's fires of a day into one entry at the first", () => {
    const fires = ["01", "02", "03"].map((h) => fire("hourly", `2026-10-24T${h}:15:00Z`));
    const [day] = weekOf(fires, BERLIN, BERLIN[0]!, false);
    expect(day?.planned).toHaveLength(1);
    expect(day?.planned[0]).toMatchObject({ count: 3, at: "2026-10-24T01:15:00Z", zoneTime: "01:15" });
  });

  it("marks the day the clocks change, a moved fire and the first of two", () => {
    const days = weekOf(
      [
        fire("gap", "2026-10-25T01:00:00Z", { dst: "gap_moved", asked_local_time: "2026-10-25T02:30:00" }),
        fire("two", "2026-10-25T01:30:00Z", { dst: "overlap_first" }),
      ],
      BERLIN,
      BERLIN[0]!,
      false,
    );
    expect(days.map((d) => d.shift)).toEqual([0, 3_600_000]);
    expect(days[1]?.planned[0]).toMatchObject({ movedFrom: "02:30", firstOfTwo: false });
    expect(days[1]?.planned[1]).toMatchObject({ firstOfTwo: true });
    expect(days[1]?.planned[1]?.movedFrom).toBeUndefined();
  });

  it("calls a day complete only when the fires read pass its end", () => {
    const fires = [fire("a", "2026-10-24T08:00:00Z"), fire("a", "2026-10-25T08:00:00Z")];
    const complete = (more: boolean, some = fires) => weekOf(some, BERLIN, BERLIN[0]!, more).map((d) => d.complete);
    expect(complete(false)).toEqual([true, true]);
    expect(complete(true)).toEqual([true, false]);
    expect(complete(true, [])).toEqual([false, false]);
  });

  it("has a row for each hour with an entry, in order", () => {
    const fires = [
      fire("b", "2026-10-24T09:00:00Z"),
      fire("c", "2026-10-24T09:30:00Z"),
      fire("a", "2026-10-25T02:00:00Z"),
    ];
    const days = weekOf(fires, BERLIN, BERLIN[0]!, false);
    expect(weekHours(days, (t) => new Date(t).getUTCHours())).toEqual([2, 9]);
  });
});

describe("triggers that are not schedules", () => {
  it("counts them over the jobs", () => {
    const cron = { kind: "cron", expression: "0 2 * * *", time_zone: "UTC" };
    const job = (triggers?: unknown[]) => ({ definition: { tasks: [], triggers } }) as unknown as Job;
    expect(otherTriggers([job([cron, { kind: "job_finished" }]), job([{ kind: "file_arrived" }]), job()])).toBe(2);
  });
});
