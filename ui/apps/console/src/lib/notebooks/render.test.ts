// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { inline, markdown, safeHref } from "./markdown.ts";
import { cellValue, rendering, TABLE_ROWS } from "./render.ts";

describe("markdown", () => {
  it("reads headings, paragraphs, lists, quotes, code and rules", () => {
    const src =
      "# Title #\n\nsome *em* and **strong**\njoined\n\n- a\n- `b`\n\n3. x\n4. y\n\n> quoted\n\n```py\nx = 1\n```\n---";
    expect(markdown(src)).toEqual([
      { t: "h", level: 1, c: [{ t: "text", v: "Title" }] },
      {
        t: "p",
        c: [
          { t: "text", v: "some " },
          { t: "em", c: [{ t: "text", v: "em" }] },
          { t: "text", v: " and " },
          { t: "strong", c: [{ t: "text", v: "strong" }] },
          { t: "text", v: " joined" },
        ],
      },
      { t: "ul", items: [[{ t: "text", v: "a" }], [{ t: "code", v: "b" }]] },
      { t: "ol", start: 3, items: [[{ t: "text", v: "x" }], [{ t: "text", v: "y" }]] },
      { t: "quote", c: [{ t: "p", c: [{ t: "text", v: "quoted" }] }] },
      { t: "pre", v: "x = 1" },
      { t: "hr" },
    ]);
  });

  it("keeps HTML as text and opens only http, https and mailto links", () => {
    expect(inline("<b>x</b>")).toEqual([{ t: "text", v: "<b>x</b>" }]);
    expect(inline("[a](https://x.example/p)")).toEqual([
      { t: "link", href: "https://x.example/p", c: [{ t: "text", v: "a" }] },
    ]);
    expect(inline("[a](javascript:alert(1))")).toEqual([
      { t: "text", v: "a" },
      { t: "text", v: ")" },
    ]);
    expect(safeHref(" mailto:a@x.example ")).toBe("mailto:a@x.example");
    expect(safeHref("data:text/html,x")).toBeUndefined();
  });

  it("reads escapes, an unclosed fence and lone markers", () => {
    expect(inline("\\*not em\\* 2 * 3")).toEqual([{ t: "text", v: "*not em* 2 * 3" }]);
    expect(markdown("```\nopen")).toEqual([{ t: "pre", v: "open" }]);
    expect(markdown("- a\n  more\n- b")).toEqual([
      { t: "ul", items: [[{ t: "text", v: "a more" }], [{ t: "text", v: "b" }]] },
    ]);
  });
});

describe("rendering", () => {
  const table = (data: unknown[], meta?: unknown) =>
    rendering(
      {
        "application/vnd.dataresource+json": { schema: { fields: [{ name: "n" }, { name: "s" }] }, data },
        "text/plain": "a frame",
      },
      meta,
      "Output",
    );

  it("shows a table first, cut at TABLE_ROWS, with the kernel's total", () => {
    expect(table([{ n: 1, s: null }, [2, { k: 1 }]])).toEqual({
      kind: "table",
      columns: ["n", "s"],
      types: ["", ""],
      rows: [
        ["1", null],
        ["2", '{"k":1}'],
      ],
      total: 2,
    });
    const many = Array.from({ length: TABLE_ROWS + 5 }, (_, i) => [i, "x"]);
    const r = table(many, { krishiv: { total_rows: 250_000 } });
    expect(r.kind === "table" && [r.rows.length, r.total]).toEqual([TABLE_ROWS, 250_000]);
  });

  it("shows a PNG only when it is base64, with its size and the plain text as alt", () => {
    expect(
      rendering({ "image/png": "iVBO\nRw0K", "text/plain": "<Figure>" }, { "image/png": { width: 640 } }, "x"),
    ).toEqual({ kind: "image", src: "data:image/png;base64,iVBORw0K", width: 640, height: undefined, alt: "<Figure>" });
    expect(rendering({ "image/png": 'x"onerror=1', "text/plain": "t" }, undefined, "x")).toEqual({
      kind: "text",
      text: "t",
    });
  });

  it("prefers Markdown to text, and notes script-only outputs", () => {
    expect(rendering({ "text/markdown": ["# a"], "text/plain": "a" }, undefined, "x")).toEqual({
      kind: "markdown",
      blocks: [{ t: "h", level: 1, c: [{ t: "text", v: "a" }] }],
    });
    expect(rendering({ "text/html": "<script>" }, undefined, "x")).toEqual({ kind: "script" });
    expect(rendering({ "text/html": "<b>", "text/plain": "b" }, undefined, "x")).toEqual({ kind: "text", text: "b" });
    expect(rendering({ "application/pdf": "x" }, undefined, "x")).toEqual({ kind: "none" });
  });

  it("writes cell values", () => {
    expect([cellValue(undefined), cellValue(true), cellValue(1n), cellValue([1])]).toEqual([null, "true", "1", "[1]"]);
  });
});

describe("Markdown from a file nobody here wrote", () => {
  const under = (ms: number, f: () => unknown) => {
    const t = performance.now();
    f();
    expect(performance.now() - t).toBeLessThan(ms);
  };

  it("reads long spaces, open brackets and deep quotes in a short time", () => {
    under(500, () => markdown(`# a${" ".repeat(20_000)}b`));
    under(500, () => markdown("[".repeat(50_000)));
    under(500, () => markdown(`${"[".repeat(50_000)}](http://x`));
    under(500, () => markdown(">".repeat(20_000)));
  });

  it("shows a text past the cap as it is", () => {
    const long = "# x\n".repeat(60_000);
    expect(markdown(long)).toEqual([{ t: "pre", v: long }]);
  });

  it("closes a heading at #s after a space only", () => {
    const text = (src: string) => markdown(src).map((b) => (b.t === "h" ? b.c : b));
    expect(text("## Title ##  ")).toEqual([[{ t: "text", v: "Title" }]]);
    expect(text("# In C#")).toEqual([[{ t: "text", v: "In C#" }]]);
    expect(text("# #")).toEqual([[]]);
  });

  it("still reads links after open brackets", () => {
    expect(markdown("a [b [c](https://x.y) [d](javascript:1)")).toEqual([
      {
        t: "p",
        c: [
          { t: "text", v: "a " },
          { t: "link", href: "https://x.y", c: [{ t: "text", v: "b [c" }] },
          { t: "text", v: " " },
          { t: "text", v: "d" },
        ],
      },
    ]);
  });
});
