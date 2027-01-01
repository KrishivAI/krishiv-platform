// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  endsWithCell,
  followStatement,
  isUse,
  lostSession,
  runSqlCell,
  type SqlIo,
  type SqlRun,
  type Statement,
} from "./sqlcell.ts";

const st = (state: Statement["state"], extra: Partial<Statement> = {}): Statement => ({
  id: "st_1",
  state,
  compute: "analytics",
  submitted_at: "2026-12-13T10:00:00Z",
  ...extra,
});

function io(states: Statement[], fail?: "run" | "result"): SqlIo & { sent: unknown[] } {
  const sent: unknown[] = [];
  let i = 0;
  return {
    sent,
    run: async (text, compute, session) => {
      sent.push({ text, compute, session });
      if (fail === "run") throw new Error("refused");
      return states[i++] as Statement;
    },
    get: async () => states[i++] as Statement,
    result: async () => {
      if (fail === "result") throw new Error("gone");
      return { columns: [{ name: "x", type: "int" }], rows: [[1]] } as never;
    },
    sleep: async () => {},
  };
}

describe("a SQL cell's run", () => {
  it("sends the text and the compute, follows the state and reads the first page", async () => {
    const calls = io([st("pending"), st("running"), st("succeeded")]);
    const seen: SqlRun[] = [];
    const run = await runSqlCell(calls, { ...req, session: "nbs_1" }, (r) => seen.push(r));
    expect(calls.sent).toEqual([{ text: "SELECT 1", compute: "analytics", session: "nbs_1" }]);
    expect(seen.map((r) => r.statement?.state)).toEqual(["pending", "running", "succeeded", "succeeded"]);
    expect(run.page?.rows).toEqual([[1]]);
  });

  it("runs without a session where the notebook has none", async () => {
    const calls = io([st("succeeded")]);
    await runSqlCell(calls, req, () => {});
    expect(calls.sent).toEqual([{ ...req, session: undefined }]);
  });

  it("reads no rows for a command or a failure", async () => {
    const cmd = await runSqlCell(io([st("succeeded", { statement_kind: "command" })]), req, () => {});
    expect(cmd.page).toBeUndefined();
    const failed = await runSqlCell(io([st("running"), st("failed")]), req, () => {});
    expect(failed.statement?.state).toBe("failed");
    expect(failed.page).toBeUndefined();
  });

  it("keeps the statement and adds the error when a call fails", async () => {
    const refused = await runSqlCell(io([], "run"), req, () => {});
    expect(refused.error).toBeInstanceOf(Error);
    const gone = await runSqlCell(io([st("succeeded")], "result"), req, () => {});
    expect(gone.statement?.state).toBe("succeeded");
    expect(gone.error).toBeInstanceOf(Error);
  });

  it("stops reading, and reporting, once stopped", async () => {
    let stop = false;
    const seen: SqlRun[] = [];
    const calls = io([st("running"), st("running"), st("succeeded")]);
    calls.sleep = async () => {
      stop = true;
    };
    await runSqlCell(
      calls,
      req,
      (r) => seen.push(r),
      () => stop,
    );
    expect(seen).toHaveLength(1);
  });

  it("follows a statement another visit sent, without sending it again", async () => {
    const calls = io([st("running"), st("succeeded")]);
    const run = await followStatement(calls, "st_1", () => {});
    expect(calls.sent).toEqual([]);
    expect(run.page?.rows).toEqual([[1]]);
  });
});

describe("a cell that sets what ends with its own statement", () => {
  it.each([
    "set spark.sql.ansi.enabled = false",
    "-- a note\n/* and\nanother */ SET x = 1",
    "CREATE OR REPLACE TEMP VIEW v AS SELECT 1",
    "create global temporary view v as select 1",
  ])("is told: %s", (s) => expect(endsWithCell(s)).toBe(true));

  it.each([
    "SELECT 1",
    "USE samples",
    "CREATE VIEW v AS SELECT 1",
    "-- USE samples\nSELECT 1",
    "SETTLE",
    "",
    "UPDATE t SET x = 1",
  ])("is not: %s", (s) => expect(endsWithCell(s)).toBe(false));
});

describe("a USE, which lasts for the next cells", () => {
  it.each(["USE samples", "-- a note\nuse samples.fleet", "/* x */ USE SCHEMA fleet"])("is one: %s", (s) =>
    expect(isUse(s)).toBe(true),
  );
  it.each(["SELECT 1", "USER", "-- USE samples\nSELECT 1", "SET x = 1"])("is none: %s", (s) =>
    expect(isUse(s)).toBe(false),
  );
});

describe("a cell whose session is gone", () => {
  const failed = (cls: string): SqlRun => ({ statement: st("failed", { error: { class: cls, message: "m" } }) });
  it("is told from another failure", () => {
    expect(lostSession(failed("INVALID_HANDLE.SESSION_CHANGED"))).toBe(true);
    expect(lostSession(failed("INVALID_HANDLE.SESSION_CLOSED"))).toBe(true);
    expect(lostSession(failed("TABLE_OR_VIEW_NOT_FOUND"))).toBe(false);
    expect(lostSession({ statement: st("succeeded") })).toBe(false);
    expect(lostSession({ error: new Error("refused") })).toBe(false);
  });
});

const req = { text: "SELECT 1", compute: "analytics" };
