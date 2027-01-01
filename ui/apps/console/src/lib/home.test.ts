// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { AlertObject } from "./alerts/document";
import type { Panel } from "./dashboards/document";
import {
  agoStart,
  agoText,
  attentionRows,
  chartsOf,
  continueRows,
  forText,
  nextFires,
  partWidths,
  recentRow,
  sampleBegun,
  requestRows,
  runningRows,
  soonText,
  type RecentItem,
} from "./home";
import type { JobFire, Run } from "./jobs/model";
import type { QueryRecord } from "./queries/model";
import type { AccessRequest } from "./requests/queries";

const AT = "2026-11-28T17:40:40Z";
const item = (more: Partial<RecentItem> = {}): RecentItem => ({
  kind: "query",
  id: "stmt_1",
  state: "succeeded",
  at: AT,
  ...more,
});
const record = {
  id: "c/s/q1",
  query_id: "q1",
  statement_id: "stmt_1",
  statement_text: "\n-- Late devices\nSELECT 1",
  state: "running",
  compute_name: "default",
  started_at: AT,
} as QueryRecord;
const run = { id: "run_1", job_id: "job_1", job_name: "daily", state: "running", started_at: AT } as Run;

describe("recentRow", () => {
  it("takes the text and the page of the query the statement ran", () => {
    expect(recentRow(item(), [record])).toEqual({
      id: "stmt_1",
      title: "Late devices",
      kind: "Query",
      icon: "code",
      at: AT,
      target: { kind: "query", query: "q1", at: { compute: record.compute_id, session: record.session_id } },
    });
  });
  it("ends a long first line", () => {
    const { title } = recentRow(item(), [{ ...record, statement_text: `SELECT ${"a".repeat(500)}` }]);
    expect([title.length, title.at(-1)]).toEqual([40, "…"]);
  });
  it("ends a long query at a word", () => {
    const text = "SELECT o.orderpriority, count(*) FROM samples.orders_10gb.orders GROUP BY 1";
    const { title } = recentRow(item(), [{ ...record, statement_text: text }]);
    expect(title).toBe("SELECT o.orderpriority, count(*) FROM…");
  });
  it("has a query without a name in one line", () => {
    const { title } = recentRow(item(), [{ ...record, statement_text: "SELECT a,\n       b\nFROM t" }]);
    expect(title).toBe("SELECT a, b FROM t");
  });
  it("has the kind as its name and no page when the list does not know it", () => {
    expect(recentRow(item({ id: "stmt_2" }), [record])).toEqual({
      id: "stmt_2",
      title: "Query",
      kind: "Query",
      icon: "code",
      at: AT,
    });
    expect(recentRow(item({ kind: "run" }), [record])).toMatchObject({ title: "Job run", kind: "Job run" });
  });
});

describe("attentionRows", () => {
  const alert = (id: string, state: string, enabled: boolean, state_since: string) =>
    ({ id, name: id, state, enabled, state_since, document: {} }) as unknown as AlertObject;
  it("has the firing alerts that are on, newest first, then the failed runs", () => {
    const rows = attentionRows(
      [
        alert("old", "triggered", true, "2026-11-28T10:00:00Z"),
        alert("fine", "ok", true, AT),
        alert("off", "triggered", false, AT),
        alert("new", "triggered", true, AT),
      ],
      [
        { ...run, state: "failed", ended_at: AT },
        { ...run, id: "run_9", state: "timed_out", ended_at: AT },
      ],
    );
    expect(rows.map((r) => r.what)).toEqual(["Alert: new", "Alert: old", "daily failed", "daily timed out"]);
    expect(rows[2]).toMatchObject({ why: "", at: AT, target: { kind: "run", job: "job_1", run: "run_1" } });
  });
});

describe("runningRows", () => {
  it("shows a query of a run that is shown once, as the run", () => {
    const other = { ...record, id: "k2", job_run_id: "run_1" };
    const elsewhere = { ...record, id: "k3", job_run_id: "run_2" };
    expect(runningRows([record, other, elsewhere], [run], new Set()).map((r) => r.id)).toEqual([
      "run_1",
      "c/s/q1",
      "k3",
    ]);
  });
  it("leaves out the statements of Home's own charts", () => {
    const chart = { ...record, id: "k4", statement_id: "s4" };
    expect(runningRows([record, chart], [], new Set(["s4"])).map((r) => r.id)).toEqual(["c/s/q1"]);
  });
  it("has the compute of a query and no start before it starts", () => {
    const [row] = runningRows([{ ...record, state: "queued", started_at: null } as QueryRecord], [], new Set());
    expect(row).toMatchObject({ title: "Late devices", word: "Queued", on: "default" });
    // The query's page reads by the engine's id, in the compute and the session it is unique in.
    expect(row?.target).toEqual({
      kind: "query",
      query: "q1",
      at: { compute: record.compute_id, session: record.session_id },
    });
    expect(row).not.toHaveProperty("since");
  });
});

describe("agoText", () => {
  it("counts whole minutes, hours and days", () => {
    const now = Date.parse(AT);
    const ago = (ms: number) => agoText(new Date(now - ms).toISOString(), now, "en");
    expect([59_999, 60_000, 3_599_999, 7_200_000, 86_400_000, 259_200_000].map(ago)).toEqual([
      "now",
      "1 minute ago",
      "59 minutes ago",
      "2 hours ago",
      "yesterday",
      "3 days ago",
    ]);
    // A server clock a little ahead.
    expect(ago(-5000)).toBe("now");
    expect(agoText("soon", now, "en")).toBe("");
    expect(agoStart("soon", now, "en")).toBe("");
    expect(agoStart(new Date(now - 86_400_000).toISOString(), now, "en")).toBe("Yesterday");
  });
});

describe("forText", () => {
  it("counts whole units, hours from the second", () => {
    const of = (ms: number) => forText(ms, "en");
    expect([-5000, 59_999, 60_000, 480_000, 7_199_999, 7_200_000, 172_800_000].map(of)).toEqual([
      "0 sec",
      "59 sec",
      "1 min",
      "8 min",
      "119 min",
      "2 hr",
      "2 days",
    ]);
  });
});

describe("requestRows", () => {
  it("says who asks for what, newest first", () => {
    const ask = (id: string, verbs: string[], created_at: string) =>
      ({
        id,
        name: "market.trades",
        object: "table/tbl_1",
        verbs,
        requester: { id: "u_2", kind: "user", name: "Mira Sand" },
        created_at,
      }) as unknown as AccessRequest;
    const rows = requestRows([ask("a", ["READ"], "2026-11-28T10:00:00Z"), ask("b", ["READ", "WRITE"], AT)]);
    expect(rows.map((r) => [r.id, r.what])).toEqual([
      ["b", "Mira Sand asks for “Can edit” on market.trades"],
      ["a", "Mira Sand asks to read market.trades"],
    ]);
    expect(rows[0]?.target).toEqual({ kind: "requests" });
  });
});

describe("continueRows", () => {
  const none = new Set<string>();
  const query = (n: number, text: string, submitted_at: string, more: object = {}) =>
    ({
      id: `k${n}`,
      statement_id: `stmt_${n}`,
      statement_text: text,
      state: "finished",
      phase: "past",
      submitted_at,
      ...more,
    }) as unknown as QueryRecord;
  it("goes on with the person's earlier queries, the same text once", () => {
    const rows = continueRows(
      [item({ id: "nb_1", kind: "notebook" }), item({ id: "stmt_1" })],
      [
        query(1, "SELECT 1", AT),
        query(2, " SELECT 1\n", "2026-11-28T10:00:00Z"),
        query(3, "SELECT 3", "2026-11-28T09:00:00Z"),
        query(4, "SELECT 4", "2026-11-28T08:00:00Z", { phase: "live" }),
        query(5, "SELECT 5", "2026-11-28T07:00:00Z", { job_run_id: "run_1" }),
      ],
      none,
    );
    expect(rows.map((r) => r.id)).toEqual(["nb_1", "stmt_1", "stmt_3"]);
  });
  it("leaves out what an alert or a table load ran in the person's name", () => {
    const alerts = [1, 2, 3, 4].map((n) => query(n, `SELECT ${n}`, AT, { source: "other" }));
    const mine = query(5, "SELECT 5", "2026-11-28T07:00:00Z", { source: "sql_editor" });
    expect(continueRows([], [...alerts, mine], none).map((r) => r.id)).toEqual(["stmt_5"]);
  });
  it("has what a client without a name sent, and knows an alert's older look by the text of a newer one", () => {
    const from = (n: number, text: string, over: object = {}) =>
      query(n, text, AT, { source: "other", statement_id: undefined, id: `q${n}`, ...over });
    const look = from(1, "SELECT late", { statement_id: "stmt_1" });
    const rows = continueRows([], [look, from(2, " SELECT late\n"), from(3, "SELECT mine")], none);
    expect(rows.map((r) => r.id)).toEqual(["q3"]);
  });
  it("has an earlier query that was not sent as a statement, with its page", () => {
    const direct = query(6, "SELECT 6", AT, { statement_id: undefined, id: "c/s/q6", query_id: "q6" });
    expect(continueRows([], [direct], none)).toMatchObject([
      { id: "c/s/q6", title: "SELECT 6", target: { kind: "query", query: "q6" } },
    ]);
  });
  it("keeps two such queries apart that have one engine id in two sessions", () => {
    const direct = (session_id: string, text: string) =>
      query(6, text, AT, { statement_id: undefined, id: `c/${session_id}/q6`, query_id: "q6", session_id });
    const rows = continueRows([], [direct("s1", "SELECT 6"), direct("s2", "SELECT 7")], none);
    expect(rows.map((r) => [r.id, r.target])).toEqual([
      ["c/s1/q6", expect.objectContaining({ at: expect.objectContaining({ session: "s1" }) })],
      ["c/s2/q6", expect.objectContaining({ at: expect.objectContaining({ session: "s2" }) })],
    ]);
  });
  it("leaves out what dashboards ran, also once its statement is no longer known", () => {
    const rows = continueRows(
      [item({ id: "stmt_1" }), item({ id: "stmt_9" })],
      [query(1, "SELECT 1", AT), query(2, "SELECT 2", AT, { statement_id: undefined })],
      new Set(["stmt_1", "k2"]),
    );
    // Nor one without a record: it has no name and no page.
    expect(rows).toEqual([]);
  });
  it("keeps the person's own query that has the text of a chart's", () => {
    const rows = continueRows([], [query(1, "SELECT ?", AT), query(2, "SELECT ?", AT)], new Set(["stmt_1"]));
    expect(rows.map((r) => r.id)).toEqual(["stmt_2"]);
  });
  it("has four rows at most", () => {
    const many = Array.from({ length: 9 }, (_, i) => item({ id: `stmt_${i + 20}` }));
    expect(continueRows(many, [], none)).toHaveLength(4);
  });
});

describe("nextFires", () => {
  it("has each job once, without the paused ones and those that have passed", () => {
    const fire = (job_id: string, fire_time: string, paused = false) => ({ job_id, fire_time, paused }) as JobFire;
    const fires = [
      fire("past", "2026-11-28T17:00:00Z"),
      fire("a", "2026-11-28T18:00:00Z"),
      fire("off", "2026-11-28T18:30:00Z", true),
      fire("a", "2026-11-28T19:00:00Z"),
      fire("b", "2026-11-29T02:00:00Z"),
    ];
    expect(nextFires(fires, Date.parse(AT)).map((f) => [f.job_id, f.fire_time])).toEqual([
      ["a", "2026-11-28T18:00:00Z"],
      ["b", "2026-11-29T02:00:00Z"],
    ]);
  });
});

describe("soonText", () => {
  const now = Date.parse(AT);
  it("names the day in the person's own time zone", () => {
    expect(soonText("2026-11-28T18:00:00Z", now, "en-GB", "UTC")).toBe("today, 18:00");
    expect(soonText("2026-11-29T02:00:00Z", now, "en-GB", "UTC")).toBe("tomorrow, 02:00");
    expect(soonText("2026-11-28T18:00:00Z", now, "en-US", "UTC")).toBe("today, 18:00");
    expect(soonText("2026-11-28T18:40:00Z", now, "en-GB", "Asia/Kolkata")).toBe("tomorrow, 00:10");
    expect(soonText("2026-12-02T05:40:00Z", now, "en-GB", "UTC")).toMatch(/^Wed.* 2 Dec, 05:40$/);
  });
});

describe("chartsOf", () => {
  it("has the first two charts as they are read", () => {
    const panel = (id: string, type: string, x: number, y: number, source = "sql") =>
      ({ id, viz: { type }, source: { type: source }, grid: { x, y, w: 6, h: 6 } }) as unknown as Panel;
    const panels = [
      panel("low", "bar", 0, 9),
      panel("right", "line", 6, 2),
      panel("number", "number", 0, 0),
      panel("left", "bar", 0, 2),
    ];
    expect(chartsOf(panels).map((p) => p.id)).toEqual(["left", "right"]);
  });
});

describe("partWidths", () => {
  it("fills every row, whatever parts there are", () => {
    for (const needs of [false, true]) {
      for (let others = 0; others <= 6; others++) {
        const widths = partWidths(needs, others);
        expect(widths).toHaveLength(others + (needs ? 1 : 0));
        for (const [of, columns] of [
          ["of12", 12],
          ["of18", 18],
        ] as const) {
          let left: number = columns;
          for (const w of widths) {
            expect(w[of], `${needs} ${others} ${of}`).toBeLessThanOrEqual(left);
            left = left - w[of] || columns;
          }
          expect(left, `${needs} ${others} ${of}`).toBe(columns);
        }
      }
    }
  });
});

describe("sampleBegun", () => {
  it("is true for the first tables of the sample only, in the order an install makes them", () => {
    const all = ["region", "nation", "supplier", "customer", "part", "partsupp", "orders", "lineitem"];
    expect(sampleBegun(["nation", "region"])).toBe(true);
    expect(sampleBegun(all.slice(0, 7).sort())).toBe(true);
    for (const names of [all, ["orders"], ["region", "my_orders"], ["region", "nation", "orders"]])
      expect(sampleBegun(names), names.join()).toBe(false);
  });
});
