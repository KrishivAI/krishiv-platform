// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { AlertObject } from "#lib/alerts/document.ts";
import type { Proposal } from "#lib/approvals/model.ts";
import type { Run } from "#lib/jobs/model.ts";
import type { QuerySummary } from "#lib/queries/model.ts";
import type { AccessRequest } from "#lib/requests/queries.ts";
import {
  alertRow,
  endText,
  find,
  horizon,
  lettersIn,
  proposalRow,
  queryName,
  queryRow,
  queuedFrom,
  requestRow,
  rowKey,
  runRow,
  runsOf,
  sectionsOf,
  startOf,
  type Row,
} from "./rows.ts";

const NOW = new Date(2026, 11, 31, 9, 10).getTime();
/** Hours before now, as the server writes a time. */
const ago = (hours: number) => new Date(NOW - hours * 3_600_000).toISOString();

const query = (more: Partial<QuerySummary>): QuerySummary => ({
  id: "q1",
  key: "c/s/q1",
  compute: "default",
  compute_id: "c",
  session: "s",
  state: "finished",
  text: "SELECT 1",
  source: "sql_editor",
  source_name: null,
  person: "Jonas Berg",
  person_id: "usr_j",
  mine: false,
  reported: false,
  text_hidden: false,
  submitted_at: ago(1),
  started_at: ago(1),
  ended_at: ago(0.9),
  wall_ms: 800,
  rows: 5,
  bytes_read: null,
  error_class: null,
  query_tag: null,
  cancel_by: null,
  ...more,
});

describe("queryRow", () => {
  it("shows the start of a long query, up to a whole word", () => {
    const text = "SELECT region, percentile(temp_c, 0.95) FROM main.ops.device_stats GROUP BY region";
    expect(queryName(query({ text }))).toBe("SELECT region, percentile(temp_c, 0.95) FROM…");
    // Nothing to end at: the text is cut inside the word. What a person searches is still the whole text.
    const word = `SELECT ${"x".repeat(80)}`;
    expect(queryName(query({ text: word }))).toBe(`SELECT ${"x".repeat(52)}…`);
    expect(queryRow(query({ text: word }), "en").words).toContain(word);
  });

  it("shows as much of a query as the list is wide", () => {
    expect([0, 358, 1000, 1499, 1500, 9000].map(lettersIn)).toEqual([60, 60, 94, 152, 65, 300]);
    const long = `SELECT ${"a, ".repeat(60)}b`;
    expect(queryRow(query({ text: long }), "en").name).toBe(long);
    expect(startOf(long, 94).length).toBeLessThanOrEqual(94);
  });

  it("says who and how long, and never the rows it read as if they were its result", () => {
    expect(queryRow(query({ mine: true }), "en")).toMatchObject({ name: "SELECT 1", line: "You, took 0.8 seconds" });
    expect(queryRow(query({ wall_ms: null }), "en").line).toBe("Jonas Berg");
  });

  it("says where a running one was started, and an agent is said to be one", () => {
    const running = query({ state: "running", ended_at: null });
    expect(queryRow(running, "en")).toMatchObject({ line: "Jonas Berg, in SQL", now: true, at: NOW - 3_600_000 });
    const agent = { ...running, source: "agent" as const, source_name: "report-agent", mine: true };
    expect(queryRow(agent, "en").line).toBe("report-agent, AI agent");
    expect(queryRow({ ...running, state: "queued", started_at: null }, "en").line).toBe("Jonas Berg, waits to start");
  });

  it("says when the compute itself reported it, as nobody else has seen it", () => {
    expect(queryRow(query({ mine: true, reported: true }), "en").line).toBe(
      "You, took 0.8 seconds, reported by the compute",
    );
  });

  it("two queries with the engine's same id are two rows", () => {
    const ids = [query({ key: "a/s/q1" }), query({ key: "b/s/q1" })].map((x) => queryRow(x, "en").id);
    expect(ids).toEqual(["a/s/q1", "b/s/q1"]);
  });

  it("is a problem only when it failed", () => {
    expect(queryRow(query({ state: "failed" }), "en")).toMatchObject({
      bad: true,
      icon: "err",
      tone: "err",
      line: "Jonas Berg, failed after 0.8 seconds",
    });
    expect(queryRow(query({ state: "cancelled" }), "en")).toMatchObject({ bad: false, icon: "code" });
  });

  it("has a name also without a text", () => {
    expect(queryRow(query({ text: "", text_hidden: true })).name).toBe("A query whose text is hidden");
    expect(queryRow(query({ text: "" })).name).toBe("A query without its text");
  });
});

const run = (more: Partial<Run>): Run => ({
  id: "run_1",
  job_id: "job_1",
  job_name: "daily_report",
  state: "succeeded",
  trigger_kind: "cron",
  parameters: {},
  repair_pass: 0,
  queued_at: ago(3),
  started_at: ago(3),
  ended_at: new Date(NOW - 3 * 3_600_000 + 12_000).toISOString(),
  ...more,
});

describe("runRow", () => {
  it("says how it went and how long it took", () => {
    expect(runRow(run({}), "en")).toMatchObject({ line: "Finished in 12 seconds", icon: "check", now: false });
    expect(runRow(run({ state: "failed" }), "en")).toMatchObject({
      line: "Failed after 12 seconds",
      bad: true,
      tone: "err",
      job: "job_1",
    });
    expect(runRow(run({ state: "running", ended_at: null }), "en")).toMatchObject({ line: "Running", now: true });
  });

  it("stands where it was queued once it ended, and says how long it took", () => {
    const long = run({ queued_at: ago(30), started_at: ago(29), ended_at: ago(1) });
    expect(runRow(long, "en").at).toBe(NOW - 30 * 3_600_000);
    expect(runRow({ ...long, state: "timed_out" }, "en").line).toBe("Stopped after 28 hours, it took too long");
    expect(runRow({ ...long, state: "cancelled" }, "en").line).toBe("Stopped after 28 hours");
    expect(runRow({ ...long, state: "cancelled", started_at: null }, "en").line).toBe("Stopped");
    expect(runRow({ ...long, state: "running", ended_at: null }, "en").at).toBe(NOW - 29 * 3_600_000);
  });

  it("is listed once from two reads, as the newer one has it", () => {
    const [was, is, other] = [run({ state: "running" }), run({ state: "failed" }), run({ id: "run_2" })];
    expect(runsOf([was], [is, other])).toEqual([is, other]);
  });

  it("is as far as either read saw it: an old page of a list read again later does not take it back", () => {
    const at = (state: string, repair_pass = 0) => run({ state, repair_pass });
    for (const [far, behind] of [
      [at("running"), at("queued")],
      [at("running"), at("waiting")],
      [at("cancelling"), at("running")],
      [at("succeeded"), at("running")],
      [at("queued", 1), at("failed")],
    ] as const) {
      expect(runsOf([far], [behind]), `${far.state} over ${behind.state}`).toEqual([far]);
      expect(runsOf([behind], [far]), `${behind.state} then ${far.state}`).toEqual([far]);
    }
    // Neither is behind: the newer read stands.
    for (const [was, is] of [
      [at("queued"), at("waiting")],
      [at("running"), at("resting")],
      [at("resting"), at("running")],
    ] as const)
      expect(runsOf([was], [is])).toEqual([is]);
  });

  it("shows a state this console does not know without calling it a problem", () => {
    expect(runRow(run({ state: "dreaming" }), "en")).toMatchObject({ bad: false, now: false });
  });
});

const alert = (more: Partial<AlertObject>): AlertObject => ({
  id: "alert_1",
  name: "bad_trades",
  document: {
    title: "Trades with a quantity of 0",
    condition: { type: "threshold", column: "n", reduce: "first", operator: "gt", threshold: 0 },
  } as unknown as AlertObject["document"],
  enabled: true,
  state: "triggered",
  state_since: ago(4),
  run_as: { kind: "person", id: "usr_a", name: "Anna Ruiz" },
  created_by: { kind: "person", id: "usr_a", name: "Anna Ruiz" },
  created_at: ago(100),
  updated_at: ago(100),
  query_changed: false,
  saved_query_version: 1,
  version: 1,
  privileges: [],
  ...more,
});

describe("alertRow", () => {
  it("says what holds, and tells no one it was told to", () => {
    expect(alertRow(alert({}), "en")).toMatchObject({
      name: "Trades with a quantity of 0",
      line: "Alert, n is above 0",
      tone: "warn",
      bad: true,
      quiet: false,
    });
  });

  it("is quiet when all is well, and when it is off whatever its last state", () => {
    expect(alertRow(alert({ state: "ok" }))).toMatchObject({ line: "No problem", quiet: true, bad: false });
    expect(alertRow(alert({ enabled: false }))).toMatchObject({ line: "Off", quiet: true, bad: false });
  });

  it("falls back to its name, and to plain words for a condition it cannot read", () => {
    expect(alertRow(alert({ document: {} }))).toMatchObject({ name: "bad_trades", line: "Alert, its limit is passed" });
  });
});

const request = (more: Partial<AccessRequest>): AccessRequest => ({
  id: "arq_1",
  object: "table/tbl_1",
  name: "market.trades",
  requester: { kind: "person", id: "usr_m", name: "Mira Sand" },
  verbs: ["READ"],
  message: "I build the weekly volume report",
  state: "open",
  created_at: ago(0.2),
  version: 1,
  ...more,
});

describe("requestRow", () => {
  it("says who asks for what, and why, for one that waits for the reader", () => {
    expect(requestRow(request({}), "usr_me")).toMatchObject({
      name: "Mira Sand asks to read market.trades",
      line: "I build the weekly volume report",
      waits: true,
    });
  });

  it("does not ask the person to answer their own", () => {
    expect(requestRow(request({}), "usr_m")).toMatchObject({
      name: "You asked to read market.trades",
      line: "Waits for an answer",
      waits: false,
    });
  });

  it("once approved does not say the verbs given were those asked for", () => {
    const row = requestRow(
      request({ state: "approved", decided_by: { kind: "person", id: "usr_a", name: "Anna" } }),
      "",
    );
    expect(row).toMatchObject({ name: "Mira Sand asks for access to market.trades", line: "Access given by Anna" });
  });
});

const proposal: Proposal = {
  id: "prp_1",
  kind: "api",
  proposer: { kind: "agent", id: "agt_1", name: "report-agent" },
  target: "drop_table",
  summary: "Tidy\u202e up",
  object_type: "table",
  object_id: "tbl_1",
  verb: "MANAGE",
  state: "open",
  created_at: ago(1),
  expires_at: ago(-1),
};

describe("proposalRow", () => {
  it("quotes the agent's words, and names the operation the platform read", () => {
    const row = proposalRow(proposal, NOW);
    expect(row).toMatchObject({
      // A sign that would turn the text around is shown, not obeyed.
      name: "report-agent asks: “Tidy\\u202e up”",
      line: "Drop table",
      waits: true,
    });
    expect(proposalRow({ ...proposal, summary: " " }, NOW).name).toBe("report-agent asks to make a change");
  });

  it("waits for nobody once its time is over", () => {
    expect(proposalRow({ ...proposal, expires_at: ago(0.5) }, NOW).waits).toBe(false);
  });
});

const row = (id: string, more: Partial<Row>): Row => ({
  kind: "query",
  id,
  at: NOW - 3_600_000,
  icon: "code",
  name: id,
  line: "",
  ...more,
});
const shape = (rows: Row[], from?: number) => sectionsOf(rows, NOW, from).map((s) => [s.id, s.rows.map((r) => r.id)]);

describe("sectionsOf", () => {
  it("puts what goes on first, then each day newest first, then the alerts without a problem", () => {
    const rows = [
      row("old", { at: NOW - 30 * 3_600_000 }),
      row("b", { at: NOW - 2_000_000 }),
      row("a", {}),
      row("runs", { now: true }),
      row("fine", { kind: "alert", quiet: true, at: 0 }),
    ];
    expect(shape(rows)).toEqual([
      ["now", ["runs"]],
      ["day0", ["b", "a"]],
      ["day-1", ["old"]],
      ["quiet", ["fine"]],
    ]);
  });

  it("puts all that waits first of all once something has waited since before today", () => {
    expect(
      shape([row("a", {}), row("new", { waits: true }), row("late", { waits: true, at: NOW - 50 * 3_600_000 })]),
    ).toEqual([
      ["waits", ["new", "late"]],
      ["day0", ["a"]],
    ]);
  });

  it("keeps back the rows below the horizon, but not what runs or waits", () => {
    const old = NOW - 5 * 3_600_000;
    const rows = [
      row("a", {}),
      row("b", { at: old }),
      row("c", { at: old, now: true }),
      row("d", { at: old, waits: true }),
    ];
    expect(shape(rows, NOW - 4 * 3_600_000)).toEqual([
      ["now", ["c"]],
      ["day0", ["a", "d"]],
    ]);
  });
});

describe("horizon", () => {
  it("is the newest of the last rows of the sources with more", () => {
    const sources = [
      { rows: [row("a", { at: 90 }), row("b", { at: 50 })], more: true },
      { rows: [row("c", { at: 80 }), row("d", { at: 70 }), row("e", { at: 1, now: true })], more: true },
      { rows: [row("f", { at: 99 })], more: false },
    ];
    expect(horizon(sources)).toBe(70);
    expect(horizon(sources.map((s) => ({ ...s, more: false })))).toBe(0);
  });

  it("goes by when the last run read was queued, not by when one that goes on was started", () => {
    const paged = [run({ id: "a", queued_at: ago(1) }), run({ id: "b", queued_at: ago(5), started_at: ago(2) })];
    const going = [{ ...run({ id: "b", state: "running", queued_at: ago(5), started_at: ago(2), ended_at: null }) }];
    const rows = runsOf(paged, going).map((r) => runRow(r, "en"));
    expect(horizon([{ rows, more: true, to: queuedFrom(paged) }])).toBe(NOW - 5 * 3_600_000);
    expect(queuedFrom([])).toBe(0);
  });

  it("is the last row of a source that has read only rows that wait, as its next page can hold newer ones", () => {
    const waiting = { rows: [row("a", { at: 95, waits: true }), row("b", { at: 85, waits: true })], more: true };
    const runs = { rows: [row("c", { at: 90 }), row("d", { at: 20 })], more: true };
    expect(horizon([waiting, runs])).toBe(85);
    expect(horizon([waiting])).toBe(85);
  });
});

describe("find", () => {
  it("needs every word, in any case, and keeps only problems when asked", () => {
    const rows = [row("a", { name: "Daily report", words: "Anna" }), row("b", { name: "report", bad: true })];
    expect(find(rows, "REPORT anna", false).map((r) => r.id)).toEqual(["a"]);
    expect(find(rows, "", true).map((r) => r.id)).toEqual(["b"]);
    expect(find(rows, "  ", false)).toHaveLength(2);
  });
});

it("ends a row with its time, or with how long it has gone on", () => {
  expect(endText(row("a", {}), NOW, "en")).toBe("08:10");
  expect(endText(row("a", { now: true, at: NOW - 130_000 }), NOW, "en")).toBe("2 minutes 10 seconds");
  expect(endText(row("a", { waits: true, at: NOW - 48 * 3_600_000 }), NOW, "en")).toBe("Tue");
  expect(endText(row("a", { quiet: true }), NOW, "en")).toBe("");
});

it("keys a row by its kind too", () => {
  expect(rowKey(row("x", { kind: "run" }))).toBe("run:x");
});
