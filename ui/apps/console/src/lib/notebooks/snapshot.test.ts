// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The results snapshot's reading: whose and when, SQL and Python cells, and what a malformed answer leaves out.
import { describe, expect, it } from "vitest";
import { isStale, readSnapshotDoc } from "./snapshot.ts";

const AT = "2026-12-18T14:02:00Z";
const stdout = (text: string) => ({ output_type: "stream", name: "stdout", text });
const doc = (cells: unknown[], more: object = {}) => ({
  saved_at: AT,
  saved_by: { id: "usr_1", name: "Anil R" },
  cells,
  ...more,
});

describe("readSnapshotDoc", () => {
  it("reads who shared it, when, and a Python cell's outputs with streams joined", () => {
    const s = readSnapshotDoc(doc([{ cell_id: "py1", source_hash: "h", outputs: [stdout("a\n"), stdout("b\n")] }]));
    expect(s).toMatchObject({ by: "Anil R", at: AT });
    expect(s?.cells.py1?.sourceHash).toBe("h");
    expect(s?.cells.py1?.sql).toBeUndefined();
    expect(s?.cells.py1?.python?.items).toEqual([{ type: "stream", name: "stdout", text: "a\nb\n" }]);
    expect(s?.cells.py1?.python?.execution).toBeUndefined();
  });

  it("reads a SQL cell by its state", () => {
    const s = readSnapshotDoc(
      doc([{ cell_id: "q1", state: "done", outputs: [{ output_type: "error", ename: "X", evalue: "near x" }] }]),
    );
    expect(s?.cells.q1?.python).toBeUndefined();
    expect(s?.cells.q1?.sql?.error).toEqual({ name: "X", message: "near x" });
  });

  it("keeps the marks of an output past the cap or with messages lost", () => {
    const s = readSnapshotDoc(
      doc([
        { cell_id: "a", outputs: [], too_large: true },
        { cell_id: "b", outputs: [stdout("x")], lost: true },
        { cell_id: "c", state: "done", outputs: [], too_large: true },
      ]),
    );
    expect(s?.cells.a?.python?.tooLarge).toBe(true);
    expect(s?.cells.b?.python?.lostSome).toBe(true);
    expect(s?.cells.c?.sql?.tooLarge).toBe(true);
  });

  it("leaves out cells with nothing to show and entries it cannot read", () => {
    const s = readSnapshotDoc(
      doc([
        { cell_id: "empty", outputs: [] },
        { cell_id: "runs", state: "running", outputs: [] },
        { cell_id: "odd", outputs: ["x", { output_type: "unknown" }] },
        { cell_id: "none" },
        { outputs: [stdout("no id")] },
        "text",
        null,
      ]),
    );
    expect(s?.cells).toEqual({});
  });

  it("has no name when the person is not known", () => {
    for (const saved_by of [undefined, null, {}, { name: "" }, { name: 3 }])
      expect(readSnapshotDoc(doc([], { saved_by }))).toEqual({ at: AT, cells: {} });
  });

  it("is no snapshot without a time or cells", () => {
    for (const d of [undefined, null, "x", [], {}, { cells: [] }, { cells: [], saved_at: "soon" }, { saved_at: AT }])
      expect(readSnapshotDoc(d)).toBeUndefined();
  });
});

describe("isStale", () => {
  it("needs both hashes and a difference", () => {
    expect(isStale({ sourceHash: "a" }, "b")).toBe(true);
    expect(isStale({ sourceHash: "a" }, "a")).toBe(false);
    expect(isStale({ sourceHash: "a" }, undefined)).toBe(false);
    expect(isStale({}, "b")).toBe(false);
  });
});
