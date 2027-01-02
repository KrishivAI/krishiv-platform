// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  dedupe,
  ended,
  DEFAULT_FILTERS,
  filterSearch,
  liveParams,
  finishedParams,
  parseFilters,
  rowKey,
  showsFinished,
  showsLive,
  inPhase,
  summaryOf,
  type QueryRecord,
} from "./model.ts";
import { startedText } from "./live.ts";
import { firstLine, zoneText } from "./words.ts";

const NOW = Date.parse("2026-12-01T12:00:00Z");

/** A served record (`QueryRecord`); its `id` is the query key the server builds from the three ids. */
const record = (over: Partial<QueryRecord>): QueryRecord => {
  const r: QueryRecord = {
    id: "",
    phase: "history",
    query_id: "q1",
    compute_id: "cmp_1",
    session_id: "s1",
    member_id: "m1",
    state: "finished",
    source: "sql_editor",
    statement_text: "SELECT 1",
    statement_hidden: false,
    reported_by: "platform",
    principal_id: "usr_asha",
    principal_name: "Asha Rao",
    principal_kind: "person",
    submitted_at: "2026-12-01T11:00:00Z",
    ...over,
  };
  return { ...r, id: r.id || [r.compute_id, r.session_id, r.query_id].join("/") };
};
const IDS = { me: "usr_asha", compute: undefined };
const row = (over: Partial<QueryRecord>) => summaryOf(record(over), "usr_asha", () => undefined);

describe("summaryOf", () => {
  it("marks what a compute reported, and a text the caller may not see", () => {
    expect(row({})).toMatchObject({ reported: false, text_hidden: false });
    expect(row({ reported_by: "compute", statement_hidden: true, statement_text: null })).toMatchObject({
      reported: true,
      text_hidden: true,
    });
  });

  it("makes a row of a served record: names, milliseconds, mine", () => {
    const r = summaryOf(
      record({ wall_ns: 1_420_000_000, rows_read: 24, bytes_scanned: 512, compute_name: "old-name" }),
      "usr_asha",
      (id) => (id === "cmp_1" ? "default" : undefined),
    );
    expect(r).toMatchObject({
      id: "q1",
      key: "cmp_1/s1/q1",
      compute: "default",
      compute_id: "cmp_1",
      state: "finished",
      person: "Asha Rao",
      person_id: "usr_asha",
      mine: true,
      wall_ms: 1420,
      rows: 24,
      bytes_read: 512,
    });
  });

  it("names a compute it does not know by the record's name, else its id", () => {
    expect(summaryOf(record({ compute_name: "gone" }), undefined, () => undefined).compute).toBe("gone");
    expect(summaryOf(record({}), undefined, () => undefined).compute).toBe("cmp_1");
  });

  it("names the compute of a record that gives its stored UUID", () => {
    const names = (id: string) => (id === "cmp_01matecs7reh2tdg3rtgg8pepa" ? "default" : undefined);
    const stored = record({ compute_id: "01a2b4e6-64f8-7445-a6c0-78d4208b3aca" });
    expect(summaryOf(stored, undefined, names).compute).toBe("default");
  });

  it("links no person the record does not name", () => {
    expect(row({ principal_name: null }).person_id).toBeNull();
  });

  it("links no service principal, nor the compute that reported a record, to a person's page", () => {
    expect(row({ principal_id: "sp_bot", principal_name: "bot", principal_kind: "service" }).person_id).toBeNull();
    const reported = row({ reported_by: "compute", principal_name: "default", principal_kind: "service" });
    expect(reported.person_id).toBeNull();
  });

  it("is mine for the principal or the actor, never without a caller", () => {
    expect(row({ principal_id: "usr_priya" }).mine).toBe(false);
    expect(row({ principal_id: "sp_bot", actor_id: "usr_asha" }).mine).toBe(true);
    expect(summaryOf(record({}), undefined, () => undefined).mine).toBe(false);
  });

  it("cancels by the statement only a live query of my own console statement", () => {
    const live = { phase: "live", state: "running", source: "sql_editor", statement_id: "stmt_1" } as const;
    expect(row(live).cancel_by).toBe("stmt_1");
    expect(row({ ...live, statement_id: null }).cancel_by).toBeNull();
    expect(row({ ...live, phase: "history", state: "finished" }).cancel_by).toBeNull();
    // Someone else's, mine only as the actor, an MCP statement (the route takes the owner's console ones alone).
    expect(row({ ...live, principal_id: "usr_priya" }).cancel_by).toBeNull();
    expect(row({ ...live, principal_id: "sp_bot", actor_id: "usr_asha" }).cancel_by).toBeNull();
    expect(row({ ...live, source: "agent" }).cancel_by).toBeNull();
    // A load, an alert's look, lineage and checks run in the person's name too.
    expect(row({ ...live, source: "other" }).cancel_by).toBeNull();
    expect(summaryOf(record(live), undefined, () => undefined).cancel_by).toBeNull();
  });

  it("takes a source this console does not know as other, and a null text as empty", () => {
    const r = row({ source: "spark_shell", statement_text: null });
    expect(r.source).toBe("other");
    expect(r.text).toBe("");
  });
});

describe("inPhase", () => {
  it("keeps one phase of a list answer that holds both", () => {
    const live = record({ phase: "live", state: "running" });
    const done = record({ query_id: "q2" });
    expect(inPhase([live, done], "live")).toEqual([live]);
    expect(inPhase([live, done], "history")).toEqual([done]);
  });
});

describe("parseFilters", () => {
  it("defaults to me, any status, the last 24 hours", () => {
    expect(parseFilters(new URLSearchParams(""), true)).toEqual(DEFAULT_FILTERS);
    expect(DEFAULT_FILTERS).toEqual({
      person: "me",
      status: "",
      compute: "",
      source: "",
      reported: "",
      time: "24h",
    });
  });

  it("reads every filter from the address", () => {
    const p = new URLSearchParams("person=everyone&status=failed&compute=etl-m&source=agent&reported=compute&time=1h");
    expect(parseFilters(p, true)).toEqual({
      person: "everyone",
      status: "failed",
      compute: "etl-m",
      source: "agent",
      reported: "compute",
      time: "1h",
    });
  });

  it("drops everyone without Monitor and unknown values", () => {
    const p = new URLSearchParams("person=everyone&status=lost&source=fax&reported=me&time=3y");
    expect(parseFilters(p, false)).toEqual(DEFAULT_FILTERS);
  });
});

describe("filterSearch", () => {
  it("writes only what differs from the defaults, in a fixed order", () => {
    expect(filterSearch(DEFAULT_FILTERS)).toBe("");
    expect(filterSearch({ ...DEFAULT_FILTERS, time: "7d", compute: "etl-m", status: "failed" })).toBe(
      "?status=failed&compute=etl-m&time=7d",
    );
  });

  it("round-trips through parseFilters", () => {
    const f = {
      person: "everyone",
      status: "running",
      compute: "a b",
      source: "job_run",
      reported: "platform",
      time: "30d",
    } as const;
    expect(parseFilters(new URLSearchParams(filterSearch(f)), true)).toEqual(f);
  });
});

describe("the two reads", () => {
  it("the live block sends ids, one state or none, and no time window", () => {
    expect(liveParams({ ...DEFAULT_FILTERS, compute: "etl-m" }, { me: "usr_asha", compute: "cmp_9" })).toEqual({
      person: "usr_asha",
      compute: "cmp_9",
    });
    expect(liveParams({ ...DEFAULT_FILTERS, status: "queued" }, IDS).status).toBe("queued");
    expect(liveParams({ ...DEFAULT_FILTERS, person: "everyone" }, IDS)).toEqual({});
  });

  it("asks for no person with what computes reported: such a record names none the platform knows", () => {
    expect(liveParams({ ...DEFAULT_FILTERS, reported: "compute" }, IDS)).toEqual({ reported_by: "compute" });
    expect(liveParams({ ...DEFAULT_FILTERS, reported: "platform" }, IDS)).toEqual({
      person: "usr_asha",
      reported_by: "platform",
    });
  });

  it("a compute the page cannot name an id for is sent as its name (the server then lists none)", () => {
    expect(liveParams({ ...DEFAULT_FILTERS, compute: "gone" }, IDS).compute).toBe("gone");
  });

  it("the ended list asks for one ended state or none, in the window", () => {
    expect(finishedParams({ ...DEFAULT_FILTERS, source: "agent", time: "1h" }, IDS, NOW)).toEqual({
      person: "usr_asha",
      source: "agent",
      from: "2026-12-01T11:00:00.000Z",
    });
    expect(finishedParams({ ...DEFAULT_FILTERS, status: "failed" }, IDS, NOW).status).toBe("failed");
    expect(finishedParams({ ...DEFAULT_FILTERS, status: "running" }, IDS, NOW).status).toBeUndefined();
  });

  it("a live status hides the finished list and a finished status hides the live block", () => {
    expect(showsFinished({ ...DEFAULT_FILTERS, status: "running" })).toBe(false);
    expect(showsLive({ ...DEFAULT_FILTERS, status: "failed" })).toBe(false);
    expect(showsLive(DEFAULT_FILTERS) && showsFinished(DEFAULT_FILTERS)).toBe(true);
  });
});

describe("ended", () => {
  it("is true only when a key of the earlier live answer is gone from the later one", () => {
    const a = rowKey(row({}));
    const b = rowKey(row({ session_id: "s2" }));
    expect(ended(new Set([a, b]), new Set([a]))).toBe(true);
    expect(ended(new Set([a]), new Set([a, b]))).toBe(false);
    expect(ended(new Set(), new Set([a]))).toBe(false);
  });

  it("tells two sessions' queries with the same engine id apart", () => {
    expect(rowKey(row({ session_id: "s1" }))).not.toBe(rowKey(row({ session_id: "s2" })));
  });
});

describe("dedupe", () => {
  it("keeps the first row of a query key (compute, session, id)", () => {
    const a = row({ state: "running", phase: "live" });
    const b = row({ state: "finished" });
    const c = row({ session_id: "s2" });
    expect(dedupe([a, b, c])).toEqual([a, c]);
  });
});

describe("firstLine", () => {
  it("is the first line that holds text, a comment included", () => {
    expect(firstLine("\n  -- Which devices?\nSELECT 1")).toBe("-- Which devices?");
    expect(firstLine("SELECT *\nFROM t")).toBe("SELECT *");
    expect(firstLine("   ")).toBe("");
  });
});

describe("startedText", () => {
  it("is the clock today and the date with the clock before", () => {
    const today = new Date(NOW);
    today.setHours(9, 5, 7);
    expect(startedText(today.toISOString(), NOW, "en-GB")).toBe("09:05:07");
    const before = new Date(NOW);
    before.setDate(before.getDate() - 3);
    before.setHours(17, 41, 0);
    expect(startedText(before.toISOString(), NOW, "en-GB")).toBe("28 Nov, 17:41");
    expect(startedText("nonsense", NOW)).toBe("");
  });
});

describe("zoneText", () => {
  it("names the offset as UTC±hh:mm", () => {
    expect(zoneText(NOW)).toMatch(/^UTC[+-]\d\d:\d\d$/);
  });
});
