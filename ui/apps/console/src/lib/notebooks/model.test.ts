// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  cellChart,
  changeKind,
  codeKindNear,
  commandKey,
  deleteCell,
  FORMAT_VERSION,
  insertCell,
  MAX_FILE_BYTES,
  moveCell,
  newCellId,
  notebookName,
  parseNotebook,
  serializeNotebook,
  withChart,
  type NotebookCell,
} from "./model.ts";

const file = (cells: unknown[], extra: Record<string, unknown> = {}) =>
  JSON.stringify({ nbformat: 4, nbformat_minor: 5, metadata: {}, cells, ...extra });

const cell = (id: string, kind: NotebookCell["kind"], source = ""): NotebookCell => ({
  id,
  kind,
  source,
  metadata: {},
});

describe("reading a notebook", () => {
  it("reads SQL, Python and Markdown cells, joining a list source", () => {
    const nb = parseNotebook(
      file([
        { cell_type: "code", id: "a1", metadata: { language: "sql" }, source: ["SELECT 1\n", "FROM t"], outputs: [] },
        { cell_type: "code", id: "b2", metadata: {}, source: "print(1)", outputs: [], execution_count: null },
        { cell_type: "markdown", id: "c3", metadata: {}, source: "# Title" },
      ]),
    );
    expect(nb.cells.map((c) => [c.id, c.kind, c.source])).toEqual([
      ["a1", "sql", "SELECT 1\nFROM t"],
      ["b2", "python", "print(1)"],
      ["c3", "markdown", "# Title"],
    ]);
    expect(nb.idsAssigned).toBe(false);
    expect(nb.storedOutputs).toBe(false);
    expect(nb.readOnly).toBeUndefined();
  });

  it("gives every cell a new id when one is missing, invalid or repeated", () => {
    for (const ids of [
      [undefined, "x"],
      ["a/b", "x"],
      ["x", "x"],
      ["", "y"],
      ["a".repeat(65), "y"],
    ]) {
      const nb = parseNotebook(file(ids.map((id) => ({ cell_type: "markdown", id, metadata: {}, source: "" }))));
      expect(nb.idsAssigned).toBe(true);
      expect(nb.cells.every((c) => /^[0-9a-f]{8}$/.test(c.id))).toBe(true);
      expect(new Set(nb.cells.map((c) => c.id)).size).toBe(2);
    }
  });

  it("marks stored outputs from the relay's flag or from outputs in the cells", () => {
    const plain = file([{ cell_type: "code", id: "a", metadata: {}, source: "", outputs: [] }]);
    expect(parseNotebook(plain, { storedOutputs: true }).storedOutputs).toBe(true);
    const withOutput = file([
      { cell_type: "code", id: "a", metadata: {}, source: "", outputs: [{ output_type: "stream", text: "x" }] },
    ]);
    expect(parseNotebook(withOutput).storedOutputs).toBe(true);
  });

  it("opens read-only a newer format, a file over 16 MiB and what is not a notebook", () => {
    const newer = file([], { metadata: { krishiv: { format_version: FORMAT_VERSION + 1 } } });
    expect(parseNotebook(newer).readOnly).toBe("newer-format");
    expect(parseNotebook(file([]), { bytes: MAX_FILE_BYTES + 1 }).readOnly).toBe("too-large");
    expect(parseNotebook(file([]), { bytes: MAX_FILE_BYTES }).readOnly).toBeUndefined();
    for (const bad of ["{", "[]", JSON.stringify({ nbformat: 3, cells: [] }), JSON.stringify({ nbformat: 4 })]) {
      expect(parseNotebook(bad)).toMatchObject({ cells: [], readOnly: "not-notebook" });
    }
  });

  it("keeps a raw cell as raw", () => {
    const nb = parseNotebook(file([{ cell_type: "raw", id: "r", metadata: {}, source: "raw text" }]));
    expect(nb.cells[0]).toMatchObject({ raw: true, source: "raw text" });
  });
});

describe("what a save keeps", () => {
  const saved = (text: string) => JSON.parse(serializeNotebook(parseNotebook(text))).cells;

  it("keeps the images pasted into a Markdown cell, and fields it does not know", () => {
    const attachments = { "i.png": { "image/png": "aGk=" } };
    const [c] = saved(
      file([{ cell_type: "markdown", id: "a", metadata: {}, source: "![i](attachment:i.png)", attachments, x: 1 }]),
    );
    expect(c).toEqual({
      cell_type: "markdown",
      id: "a",
      metadata: {},
      source: "![i](attachment:i.png)",
      attachments,
      x: 1,
    });
  });

  it("writes no attachments on a cell made code, where nbformat allows none", () => {
    const nb = parseNotebook(
      file([{ cell_type: "markdown", id: "a", metadata: {}, source: "", attachments: { "i.png": {} } }]),
    );
    const doc = JSON.parse(serializeNotebook({ ...nb, cells: changeKind(nb.cells, 0, "python") }));
    expect(doc.cells[0]).not.toHaveProperty("attachments");
  });

  it("reads SQL by metadata.krishiv.language, by the bare key when it is alone, and writes the first", () => {
    const code = (id: string, metadata: unknown) => ({ cell_type: "code", id, metadata, source: "", outputs: [] });
    const text = file([
      code("a", { krishiv: { language: "sql", note: 1 } }),
      code("b", { language: "SQL" }),
      code("c", { language: "sql", krishiv: { language: "python" } }),
      code("d", { language: "python" }),
    ]);
    expect(parseNotebook(text).cells.map((c) => c.kind)).toEqual(["sql", "sql", "python", "python"]);
    expect(saved(text).map((c: { metadata: unknown }) => c.metadata)).toEqual([
      { krishiv: { language: "sql", note: 1 } },
      { krishiv: { language: "sql" } },
      { krishiv: { language: "python" } },
      { language: "python" },
    ]);
  });

  it("drops the SQL mark of a cell made Python", () => {
    const nb = parseNotebook(
      file([{ cell_type: "code", id: "a", metadata: { krishiv: { language: "sql" } }, source: "" }]),
    );
    const doc = JSON.parse(serializeNotebook({ ...nb, cells: changeKind(nb.cells, 0, "python") }));
    expect(doc.cells[0].metadata).toEqual({});
  });
});

describe("cells without ids in a file the page does not save", () => {
  it("have the same ids at each open, from their places", () => {
    const text = file([1, 2].map(() => ({ cell_type: "markdown", metadata: {}, source: "" })));
    const ids = (t: string, readOnly: boolean) => parseNotebook(t, { readOnly }).cells.map((c) => c.id);
    expect(ids(text, true)).toEqual(["cell-1", "cell-2"]);
    expect(ids(text, false)).not.toEqual(ids(text, false));
    const newer = file([{ cell_type: "markdown", metadata: {}, source: "" }], {
      metadata: { krishiv: { format_version: FORMAT_VERSION + 1 } },
    });
    expect(ids(newer, false)).toEqual(["cell-1"]);
  });
});

describe("saving a notebook", () => {
  it("writes 4.5 with ids, code cells without outputs or counts, and SQL by metadata.krishiv.language", () => {
    const text = serializeNotebook({
      metadata: { kernelspec: { name: "python3" }, krishiv: { compute: "cmp_1" } },
      cells: [
        { ...cell("a", "sql", "SELECT 1"), metadata: { tags: ["x"] } },
        { ...cell("b", "python", "x = 1"), metadata: { language: "sql" } },
        cell("c", "markdown", "# T"),
        { ...cell("d", "markdown", "raw"), raw: true },
      ],
    });
    const doc = JSON.parse(text);
    expect(doc).toMatchObject({ nbformat: 4, nbformat_minor: 5 });
    expect(doc.metadata).toEqual({
      kernelspec: { name: "python3" },
      krishiv: { compute: "cmp_1", format_version: FORMAT_VERSION },
    });
    expect(doc.cells).toEqual([
      {
        cell_type: "code",
        id: "a",
        metadata: { tags: ["x"], krishiv: { language: "sql" } },
        source: "SELECT 1",
        outputs: [],
        execution_count: null,
      },
      { cell_type: "code", id: "b", metadata: {}, source: "x = 1", outputs: [], execution_count: null },
      { cell_type: "markdown", id: "c", metadata: {}, source: "# T" },
      { cell_type: "raw", id: "d", metadata: {}, source: "raw" },
    ]);
  });

  it("round-trips what it reads, outputs dropped", () => {
    const original = file([
      { cell_type: "code", id: "a", metadata: { krishiv: { language: "sql" } }, source: "SELECT 1", outputs: [{}] },
      { cell_type: "markdown", id: "b", metadata: {}, source: "text" },
    ]);
    const nb = parseNotebook(original);
    const again = parseNotebook(serializeNotebook(nb));
    expect(again.cells).toEqual(nb.cells);
    expect(again.storedOutputs).toBe(false);
  });
});

describe("cell operations", () => {
  const cells = [cell("a", "sql"), cell("b", "python"), cell("c", "markdown")];

  it("inserts above and below, at the end when out of range", () => {
    expect(insertCell(cells, 1, "above", "sql")).toMatchObject({ index: 1 });
    expect(insertCell(cells, 1, "below", "sql")).toMatchObject({ index: 2 });
    const end = insertCell(cells, -1, "below", "markdown");
    expect(end.index).toBe(3);
    expect(end.cells[3]).toMatchObject({ kind: "markdown", source: "" });
    expect(new Set(end.cells.map((c) => c.id)).size).toBe(4);
  });

  it("changes a kind, keeping text and id, never a raw cell's", () => {
    expect(changeKind(cells, 2, "python")[2]).toMatchObject({ id: "c", kind: "python" });
    const raw = [{ ...cell("r", "markdown"), raw: true }];
    expect(changeKind(raw, 0, "sql")[0]?.kind).toBe("markdown");
  });

  it("deletes and selects the next cell, else the one before", () => {
    expect(deleteCell(cells, 1)).toMatchObject({ index: 1 });
    expect(deleteCell(cells, 2)).toMatchObject({ index: 1 });
    expect(deleteCell([cell("a", "sql")], 0)).toEqual({ cells: [], index: -1 });
  });

  it("moves a cell one place and not past either end", () => {
    expect(moveCell(cells, 0, 1).cells.map((c) => c.id)).toEqual(["b", "a", "c"]);
    expect(moveCell(cells, 0, -1)).toMatchObject({ index: 0 });
    expect(moveCell(cells, 2, 1).cells.map((c) => c.id)).toEqual(["a", "b", "c"]);
  });

  it("gives a Markdown cell turned code the kind of the code cell above, else SQL", () => {
    expect(codeKindNear(cells, 2)).toBe("python");
    expect(codeKindNear(cells, 0)).toBe("sql");
  });

  it("makes ids of 8 hex characters not already taken", () => {
    const id = newCellId(new Set(["00000000"]));
    expect(id).toMatch(/^[0-9a-f]{8}$/);
  });
});

describe("command-mode keys", () => {
  const key = (k: string, mods: Partial<KeyboardEvent> = {}) => ({
    key: k,
    shiftKey: false,
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    ...mods,
  });

  it("follows Jupyter's keys", () => {
    expect(commandKey(key("Enter"), false)).toEqual({ kind: "edit" });
    expect(commandKey(key("Enter", { shiftKey: true }), false)).toEqual({ kind: "run", advance: true });
    expect(commandKey(key("Enter", { ctrlKey: true }), false)).toEqual({ kind: "run", advance: false });
    expect(commandKey(key("Enter", { metaKey: true }), false)).toEqual({ kind: "run", advance: false });
    expect(commandKey(key("a"), false)).toEqual({ kind: "insert", where: "above" });
    expect(commandKey(key("B"), false)).toEqual({ kind: "insert", where: "below" });
    expect(commandKey(key("m"), false)).toEqual({ kind: "change", to: "markdown" });
    expect(commandKey(key("y"), false)).toEqual({ kind: "change", to: "code" });
    expect(commandKey(key("ArrowDown"), false)).toEqual({ kind: "select", by: 1 });
    expect(commandKey(key("k"), false)).toEqual({ kind: "select", by: -1 });
  });

  it("deletes on the second D only", () => {
    expect(commandKey(key("d"), false)).toEqual({ kind: "arm-delete" });
    expect(commandKey(key("d"), true)).toEqual({ kind: "delete" });
  });

  it("leaves modified keys and other keys to the browser", () => {
    expect(commandKey(key("a", { ctrlKey: true }), false)).toBeNull();
    expect(commandKey(key("a", { shiftKey: true }), false)).toBeNull();
    expect(commandKey(key("Enter", { altKey: true }), false)).toBeNull();
    expect(commandKey(key("x"), false)).toBeNull();
    expect(commandKey(key("Tab"), false)).toBeNull();
  });
});

describe("the header's name", () => {
  it("is the file name without .ipynb", () => {
    expect(notebookName("reports/daily.ipynb")).toBe("daily");
    expect(notebookName("x.IPYNB")).toBe("x");
    expect(notebookName(".ipynb")).toBe(".ipynb");
  });
});

describe("a cell's chart", () => {
  it("is read from the cell's metadata", () => {
    expect(cellChart({})).toBeUndefined();
    expect(cellChart({ krishiv: { chart: "bar" } })).toBeUndefined();
    expect(cellChart({ krishiv: { chart: { x: "day", y: 3 } } })).toEqual({ x: "day", y: "" });
  });
  it("is set and taken away without touching the rest", () => {
    const before = { tags: ["a"], krishiv: { kept: 1 } };
    const chart = { x: "day", y: "total" };
    expect(withChart(before, chart)).toEqual({ tags: ["a"], krishiv: { kept: 1, chart } });
    expect(withChart(withChart(before, chart), undefined)).toEqual(before);
    expect(withChart(withChart({}, chart), undefined)).toEqual({});
    expect(before).toEqual({ tags: ["a"], krishiv: { kept: 1 } });
  });
});
