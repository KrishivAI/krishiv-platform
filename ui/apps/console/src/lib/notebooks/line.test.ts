// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { pythonLine, sqlLine } from "./line.ts";
import { pyError } from "./py-error.ts";
import type { SqlRun } from "./sqlcell.ts";

const statement = (s: object) => ({ statement: { id: "s", compute: "default", ...s } }) as unknown as SqlRun;
const stored = { partial: false, cancelled: false, tooLarge: false };

describe("the line under a SQL cell", () => {
  it("is the kind alone before a run", () => expect(sqlLine(undefined, undefined, 0, "en")).toBe("SQL"));
  it("says how long a run took", () =>
    expect(sqlLine(statement({ state: "succeeded", elapsed_ms: 600 }), undefined, 0, "en")).toBe("SQL, 600 ms"));
  it("counts whole seconds by the page's clock", () =>
    expect(sqlLine({ ...statement({ state: "running" }), started: 1_000 }, undefined, 3_900, "en")).toBe(
      "SQL, running for 2 s",
    ));
  it("names the compute it waits for", () =>
    expect(sqlLine(statement({ state: "pending" }), undefined, 0, "en")).toBe("SQL, queued on default"));
  it("says when a run did not get to the server", () =>
    expect(sqlLine({ error: new Error("x") } as unknown as SqlRun, undefined, 0, "en")).toBe("SQL, failed"));
  it("tells a stored result from this visit's", () => {
    expect(sqlLine(undefined, stored, 0, "en")).toBe("SQL, run earlier");
    expect(sqlLine(undefined, { ...stored, cancelled: true }, 0, "en")).toBe("SQL, stopped");
  });
});

describe("the line under a Python cell", () => {
  it("follows the run", () => {
    expect(pythonLine(undefined, undefined, 0, "en")).toBe("Python");
    expect(pythonLine({ state: "running", started: 0 }, undefined, 1_200, "en")).toBe("Python, running for 1 s");
    expect(pythonLine({ state: "ok", ms: 1_400 }, undefined, 0, "en")).toBe("Python, 1.4 s");
    expect(pythonLine({ state: "ok" }, undefined, 0, "en")).toBe("Python, done");
    expect(pythonLine({ state: "error" }, undefined, 0, "en")).toBe("Python, failed");
    expect(pythonLine({ state: "error" }, "stopped", 0, "en")).toBe("Python, stopped");
    expect(pythonLine({ state: "running", started: 0 }, "failed", 1_200, "en")).toBe("Python, running for 1 s");
  });
  it("says how an earlier visit's run ended, when not well", () => {
    expect(pythonLine(undefined, "failed", 0, "en")).toBe("Python, failed");
    expect(pythonLine(undefined, "stopped", 0, "en")).toBe("Python, stopped");
  });
});

describe("a Python error in few words", () => {
  const of = (ename: string, evalue: string, ...traceback: string[]) => pyError({ ename, evalue, traceback });
  it("has the cell's line, not the library's, and Python's tip", () =>
    expect(
      of(
        "AttributeError",
        "'DataFrame' object has no attribute 'groupby_symbol'",
        "Traceback (most recent call last)",
        "Cell In[3], line 2\n      1 t = spark.table('trades')\n----> 2 t.groupby_symbol()",
        "File /opt/lib/sql.py, line 911",
        "AttributeError: 'DataFrame' object has no attribute 'groupby_symbol'. Did you mean: 'groupBy'?",
      ),
    ).toEqual({ title: "'DataFrame' object has no attribute 'groupby_symbol'", line: 2, tip: "groupBy" }));
  it("keeps the kind before a single word", () =>
    expect(of("KeyError", "'price'")).toEqual({ title: "KeyError: 'price'" }));
  it("reads a syntax error's place", () =>
    expect(of("SyntaxError", "invalid syntax (3318.py, line 4)")).toEqual({ title: "invalid syntax", line: 4 }));
  it("leaves the engine's class to the full error", () =>
    expect(of("AnalysisException", "[UNRESOLVED_COLUMN.WITH_SUGGESTION] A column cannot be found.\nmore")).toEqual({
      title: "A column cannot be found",
    }));
  it("is the kind alone when the error says nothing", () =>
    expect(of("ValueError", "")).toEqual({ title: "ValueError" }));
});
