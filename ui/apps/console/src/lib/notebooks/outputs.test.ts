// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  applyMessage,
  applyRead,
  emptyOutput,
  fileOutputs,
  needsRead,
  plainTraceback,
  release,
  sourceHash,
  type CellOutput,
} from "./outputs.ts";
import type { CellTableRow, Numbering } from "./wire.ts";

const n = (execution: string, seq: number, extra: Partial<Numbering> = {}): Numbering => ({
  execution,
  kernel_no: 1,
  exec_no: execution === "B" ? 2 : 1,
  seq,
  stored: true,
  cell_id: "c",
  ...extra,
});
const out = (text: string) => ({ header: { msg_type: "stream" }, content: { name: "stdout", text } });
const start = { header: { msg_type: "execute_input" }, content: {} };

function feed(o: CellOutput, msgs: [Numbering, ReturnType<typeof out> | typeof start][], table?: CellTableRow) {
  const effects: string[] = [];
  for (const [num, m] of msgs) {
    const r = applyMessage(o, num, m, table);
    o = r.out;
    effects.push(r.effect);
  }
  return { o, effects };
}
const texts = (o: CellOutput) => o.items.map((i) => (i.type === "stream" ? i.text : i.type));

describe("applyMessage", () => {
  it("shows a run from its start, each message once", () => {
    const { o } = feed(emptyOutput(), [
      [n("A", 0), start],
      [n("A", 1), out("a")],
      [n("A", 1), out("a")],
      [n("A", 2), out("b")],
    ]);
    expect(texts(o)).toEqual(["ab"]);
    expect(o).toMatchObject({ execution: "A", seq: 2, fromStart: true, lost: 0 });
  });

  it("a new run's start replaces the shown run", () => {
    const { o } = feed(emptyOutput(), [
      [n("A", 0), start],
      [n("A", 1), out("old")],
      [n("B", 0), start],
      [n("B", 1), out("new")],
    ]);
    expect(texts(o)).toEqual(["new"]);
  });

  const gap = () =>
    feed(emptyOutput(), [
      [n("A", 0), start],
      [n("A", 1), out("1 ")],
      [n("A", 4), out("4 ")],
      [n("A", 5), out("5 ")],
    ]);
  const object = (seq: number, text: string) => ({
    execution: "A",
    kernel_no: 1,
    exec_no: 1,
    seq,
    outputs: [{ output_type: "stream", name: "stdout", text }],
  });

  it("a gap asks for one read and holds what follows; the read fills it, each message once", () => {
    const { o, effects } = gap();
    expect(effects).toEqual(["none", "none", "read", "none"]);
    expect(texts(o)).toEqual(["1 "]);
    const read = applyRead(o, object(4, "1 2 3 4 "));
    expect(texts(read)).toEqual(["1 2 3 4 5 "]);
    expect(read).toMatchObject({ seq: 5, lost: 0 });
    expect(read.held).toBeUndefined();
    expect(texts(feed(read, [[n("A", 6), out("6")]]).o)).toEqual(["1 2 3 4 5 6"]);
  });

  it("a gap the object does not fill, or a read that failed, counts what is missing", () => {
    const { o } = gap();
    const short = applyRead(o, object(2, "1 2 "));
    expect(texts(short)).toEqual(["1 2 4 5 "]);
    expect(short).toMatchObject({ seq: 5, lost: 1 });
    expect(texts(release(o))).toEqual(["1 4 5 "]);
    expect(release(o)).toMatchObject({ seq: 5, lost: 2 });
  });

  it("a later gap of the same execution reads no more", () => {
    const { effects } = feed(release(gap().o), [[n("A", 9), out("9")]]);
    expect(effects).toEqual(["none"]);
  });

  it("a new run drops what was held for the one before", () => {
    const { o } = feed(gap().o, [
      [n("B", 0), start],
      [n("B", 1), out("new")],
    ]);
    expect(o.held).toBeUndefined();
    expect(texts(applyRead(o, object(4, "old")))).toEqual(["new"]);
  });

  it("a new run seen past its start counts what the cap dropped", () => {
    const { o } = feed(emptyOutput(), [[n("A", 5), out("late")]]);
    expect(o).toMatchObject({ execution: "A", lost: 4, fromStart: false });
  });

  it("an older run's late lines are shown as not stored and kept", () => {
    const { o } = feed(emptyOutput(), [
      [n("B", 0), start],
      [n("A", 7, { exec_no: 1 }), out("thread")],
    ]);
    expect(o.execution).toBe("B");
    expect(o.items).toEqual([{ type: "stream", name: "stdout", text: "thread", notStored: true }]);
    expect(o.kept).toHaveLength(1);
  });

  it("the shown run's first unstored message reads once and marks the rest", () => {
    const { o, effects } = feed(emptyOutput(), [
      [n("A", 0), start],
      [n("A", 1), out("1")],
      [n("A", 2, { stored: false }), out("2")],
      [n("A", 3, { stored: false }), out("3")],
    ]);
    expect(effects).toEqual(["none", "none", "read", "none"]);
    expect(o.items).toEqual([
      { type: "stream", name: "stdout", text: "1" },
      { type: "stream", name: "stdout", text: "23", notStored: true },
    ]);
  });

  it("clear_output with wait clears at the next output", () => {
    let o = feed(emptyOutput(), [
      [n("A", 0), start],
      [n("A", 1), out("1")],
    ]).o;
    o = applyMessage(o, n("A", 2), { header: { msg_type: "clear_output" }, content: { wait: true } }).out;
    expect(texts(o)).toEqual(["1"]);
    o = applyMessage(o, n("A", 3), out("2")).out;
    expect(texts(o)).toEqual(["2"]);
  });
});

describe("applyRead", () => {
  const obj = (execution: string, seq: number, lines: string[]) => ({
    execution,
    kernel_no: 1,
    exec_no: execution === "B" ? 2 : 1,
    seq,
    outputs: lines.map((text) => ({ output_type: "stream", name: "stdout", text })),
  });

  it("shows the object, then the kept lines of its run above its number", () => {
    let o = feed(emptyOutput(), [
      [n("A", 0), start],
      [n("B", 3), out("b3")],
    ]).o;
    // B is a run that lost... here: B came past its start with no table, a new run (cap); read the object of A.
    o = { ...o, execution: "A", kernelNo: 1, execNo: 1, seq: 0, fromStart: false, items: [] };
    o = { ...o, kept: [{ n: n("A", 2), item: { type: "stream", name: "stdout", text: "a2" } }] };
    const r = applyRead(o, obj("A", 1, ["a1"]));
    expect(texts(r)).toEqual(["a1a2"]);
    expect(r.seq).toBe(2);
    expect(r.kept).toEqual([]);
  });

  it("keeps a run shown from its start that has no acked number", () => {
    const o = feed(emptyOutput(), [
      [n("B", 0), start],
      [n("B", 1), out("new")],
    ]).o;
    const table = { cell_id: "c", execution: "B", kernel_no: 1, exec_no: 2, acked_seq: null };
    expect(applyRead(o, obj("A", 9, ["old"]), table)).toBe(o);
    expect(applyRead(o, undefined, table)).toBe(o);
  });

  it("an absent object clears what was read from the store", () => {
    const o = applyRead(emptyOutput(), obj("A", 2, ["x"]));
    expect(applyRead(o, undefined).items).toEqual([]);
  });
});

describe("needsRead", () => {
  const row = (execution: string, acked_seq: number | null): CellTableRow => ({
    cell_id: "c",
    execution,
    kernel_no: 1,
    exec_no: 1,
    acked_seq,
  });
  it("reads when the bridge acked past what is shown, or names another execution", () => {
    const o = applyRead(emptyOutput(), { execution: "A", kernel_no: 1, exec_no: 1, seq: 2, outputs: [] });
    expect(needsRead(o, row("A", 2))).toBe(false);
    expect(needsRead(o, row("A", 4))).toBe(true);
    expect(needsRead(o, row("B", null))).toBe(true);
    expect(needsRead(o, undefined)).toBe(false);
  });
});

it("strips ANSI colours from a traceback", () => {
  expect(plainTraceback(["\u001b[0;31mNameError\u001b[0m: x", "line"])).toBe("NameError: x\nline");
});

describe("stored object marks", () => {
  const obj = { execution: "A", kernel_no: 1, exec_no: 1, seq: 3, outputs: [] as unknown[] };

  it("keeps the source hash and the too-large mark of a read", () => {
    const o = applyRead(emptyOutput(), { ...obj, source_hash: "ab", too_large: true });
    expect(o).toMatchObject({ execution: "A", sourceHash: "ab", tooLarge: true, items: [] });
  });

  it("takes the marks of an object that has nothing new to show", () => {
    const shown = applyRead(emptyOutput(), { ...obj, outputs: [{ output_type: "stream", name: "stdout", text: "x" }] });
    const again = applyRead(shown, { ...obj, too_large: true, source_hash: "cd" });
    expect(again).toMatchObject({ tooLarge: true, sourceHash: "cd" });
    expect(texts(again)).toEqual(["x"]);
    expect(applyRead(again, { ...obj, too_large: true, source_hash: "cd" })).toBe(again);
  });

  it("takes the store's mark that the bridge lost a part, which names no count", () => {
    expect(applyRead(emptyOutput(), { ...obj, lost: true })).toMatchObject({ lostSome: true, lost: 0 });
    expect(applyRead(emptyOutput(), obj).lostSome).toBe(false);
  });

  it("a new run forgets the marks of the one before", () => {
    const marked = applyRead(emptyOutput(), { ...obj, source_hash: "ab", too_large: true });
    const { o } = feed(marked, [[n("B", 0), start]]);
    expect(o.sourceHash).toBeUndefined();
    expect(o.tooLarge).toBe(false);
  });

  it("hashes a source as SHA-256 hex of its UTF-8", async () => {
    expect(await sourceHash("")).toBe("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    expect(await sourceHash("abc")).toBe("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
  });
});

describe("fileOutputs", () => {
  const doc = {
    nbformat: 4,
    cells: [
      { id: "a1", cell_type: "code", outputs: [{ output_type: "stream", name: "stdout", text: ["1", "2"] }] },
      { id: "b2", cell_type: "code", outputs: [] },
      { id: "c3", cell_type: "markdown" },
      { id: "d4", cell_type: "code", outputs: [{ output_type: "error", ename: "E", evalue: "v", traceback: [] }] },
    ],
  };

  it("keys the file's outputs by its cell ids, leaving out cells without any", () => {
    const f = fileOutputs(doc);
    expect(Object.keys(f)).toEqual(["a1", "d4"]);
    expect(f.a1).toEqual([{ type: "stream", name: "stdout", text: "12" }]);
  });

  it("keys them by place when the page gave the cells new ids", () => {
    expect(Object.keys(fileOutputs(doc, ["p", "q", "r", "s"]))).toEqual(["p", "s"]);
  });

  it("reads nothing from what is not a notebook", () => {
    expect(fileOutputs(null)).toEqual({});
    expect(fileOutputs({ cells: "x" })).toEqual({});
  });
});
