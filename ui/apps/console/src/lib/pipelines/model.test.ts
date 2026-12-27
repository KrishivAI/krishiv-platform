// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  byFolder,
  changedDatasets,
  datasetsOf,
  deployBody,
  fieldProblems,
  fileChanges,
  managedBy,
  pathProblem,
  problemsOf,
  sameFiles,
  undecided,
  yamlLine,
  type PipelinePlan,
  type PlannedDataset,
} from "./model.ts";
import { principalText } from "./people.ts";
import { changeText, kindText, sourceText, stateText, stateTone } from "./text.ts";

const dataset = (name: string, over: Partial<PlannedDataset> = {}): PlannedDataset => ({
  name,
  kind: "materialized_view",
  change: "unchanged",
  reasons: [],
  warnings: [],
  reads: [],
  user_code: false,
  decisions: [],
  full_refresh_may_lose_data: false,
  ...over,
});
const plan = (...datasets: PlannedDataset[]): PipelinePlan => ({ version: 8, fingerprint: "f1", datasets });

describe("the files of a pipeline", () => {
  it("refuses the paths the server refuses", () => {
    expect(pathProblem("", [])).toBe("empty");
    expect(pathProblem(`${"a".repeat(508)}.sql`, [])).toBeUndefined();
    expect(pathProblem(`${"a".repeat(509)}.sql`, [])).toBe("long");
    // The limit counts bytes: 255 letters of two bytes and ".sql" are 514.
    expect(pathProblem(`${"é".repeat(255)}.sql`, [])).toBe("long");
    expect(pathProblem("a\\b.sql", [])).toBe("characters");
    expect(pathProblem("a\u0007.sql", [])).toBe("characters");
    for (const path of ["/a.sql", "a//b.sql", "../a.sql", "a/./b.sql"]) expect(pathProblem(path, [])).toBe("segment");
    expect(pathProblem("a.txt", [])).toBe("ending");
    expect(pathProblem("a.SQL", [])).toBe("ending");
    expect(pathProblem("a.sql", ["a.sql"])).toBe("taken");
    for (const path of ["a.sql", "transformations/a b.py", "x.yml", "x.yaml"])
      expect(pathProblem(path, ["other.sql"])).toBeUndefined();
  });

  it("puts the root first, then the folders by name", () => {
    expect(byFolder(["t/b.sql", "spark-pipeline.yml", "a/x/c.py", "t/a.sql"])).toEqual([
      { folder: "", files: [{ path: "spark-pipeline.yml", name: "spark-pipeline.yml" }] },
      { folder: "a/x", files: [{ path: "a/x/c.py", name: "c.py" }] },
      {
        folder: "t",
        files: [
          { path: "t/a.sql", name: "a.sql" },
          { path: "t/b.sql", name: "b.sql" },
        ],
      },
    ]);
  });

  it("compares files by path and text, in any order", () => {
    const a = { path: "a.sql", content: "1" };
    const b = { path: "b.sql", content: "2" };
    expect(sameFiles([a, b], [b, a])).toBe(true);
    expect(sameFiles([a, b], [a])).toBe(false);
    expect(sameFiles([a], [{ ...a, content: "3" }])).toBe(false);
    expect(sameFiles([a], [{ ...a, path: "c.sql" }])).toBe(false);
  });

  it("names what was added, removed and changed; an empty new file counts", () => {
    const before = [
      { path: "same.sql", content: "s" },
      { path: "old.sql", content: "o" },
      { path: "edit.sql", content: "1" },
    ];
    const after = [
      { path: "edit.sql", content: "2" },
      { path: "same.sql", content: "s" },
      { path: "empty.sql", content: "" },
    ];
    expect(fileChanges(before, after)).toEqual([
      { path: "edit.sql", kind: "changed", before: "1", after: "2" },
      { path: "empty.sql", kind: "added", before: "", after: "" },
      { path: "old.sql", kind: "removed", before: "o", after: "" },
    ]);
  });
});

describe("the problems of a refusal", () => {
  it("reads each problem as far as the server placed it", () => {
    const problems = [
      { message: "Unknown column", file: "a.sql", line: 3, column: 8, dataset: "main.s.t", class: "X" },
      { message: "A cycle", line: 0, column: 1.5, file: "" },
      { file: "no-message.sql" },
      null,
      "text",
    ];
    expect(problemsOf({ problems })).toEqual([
      { message: "Unknown column", file: "a.sql", line: 3, column: 8, dataset: "main.s.t" },
      { message: "A cycle", file: undefined, line: undefined, column: undefined, dataset: undefined },
    ]);
    for (const details of [undefined, null, "x", [], {}, { problems: "x" }]) expect(problemsOf(details)).toEqual([]);
  });

  it("puts a refused field at its key, and leaves out fields that are no file", () => {
    const files = [{ path: "spark-pipeline.yml", content: "name: a\nstorage: s3://b\n" }];
    const at = (field: string) => fieldProblems([{ field, problem: "No" }], files)[0];
    expect(at("spark-pipeline.yml: storage")).toMatchObject({ file: "spark-pipeline.yml", line: 2, message: "No" });
    expect(at("spark-pipeline.yml: catalog")).toMatchObject({ file: "spark-pipeline.yml", line: undefined });
    expect(at("spark-pipeline.yml")).toMatchObject({ file: "spark-pipeline.yml", line: undefined });
    expect(at("name")).toBeUndefined();
    expect(at("spark-pipeline.yml.bak: storage")).toBeUndefined();
    expect(fieldProblems({ problems: [] }, files)).toEqual([]);
    expect(fieldProblems([null, { field: 1, problem: "x" }, { field: "spark-pipeline.yml" }], files)).toEqual([]);
  });

  it("finds a key only at the root of the file", () => {
    expect(yamlLine("a: 1\nb:\n  storage: x\nstorage: y", "storage")).toBe(4);
    expect(yamlLine("  storage: x", "storage")).toBeUndefined();
    expect(yamlLine("storages: x", "storage")).toBeUndefined();
  });
});

describe("what a deploy needs", () => {
  const p = plan(
    dataset("same"),
    dataset("added", { change: "added" }),
    dataset("key", { change: "key_changed", decisions: ["keep", "full_refresh"] }),
    dataset("gone", { change: "removed" }),
    dataset("def", { change: "definition_changed", decisions: ["full_refresh"] }),
  );

  it("shows the datasets with a decision first and leaves out the unchanged ones", () => {
    expect(changedDatasets(p).map((d) => d.name)).toEqual(["key", "def", "added", "gone"]);
  });

  it("counts a choice the dataset does not offer as missing", () => {
    expect(undecided(p, {})).toBe(2);
    expect(undecided(p, { key: "keep", def: "keep" })).toBe(1);
    expect(undecided(p, { key: "keep", def: "full_refresh" })).toBe(0);
  });

  it("always sends the plan's fingerprint, with the decisions where some were made", () => {
    expect(deployBody(p, { key: "keep", def: "full_refresh", other: "keep" }, false)).toEqual({
      decisions: { key: "keep", def: "full_refresh" },
      fingerprint: "f1",
    });
    expect(deployBody(plan(dataset("a", { change: "added" })), {}, false)).toEqual({ fingerprint: "f1" });
    expect(deployBody(plan(), {}, true)).toEqual({ fingerprint: "f1", accept_diverged: true });
  });

  it("reads the datasets a refusal names", () => {
    expect(datasetsOf({ datasets: ["main.a", { name: "main.b" }, { other: 1 }, 3, ""] })).toEqual(["main.a", "main.b"]);
    for (const none of [undefined, null, [], {}, { datasets: "main.a" }]) expect(datasetsOf(none)).toEqual([]);
  });
});

describe("the words", () => {
  it("names a project that manages the pipeline", () => {
    expect(managedBy({ managed_by: "project:prj_1" })).toBe("prj_1");
    expect(managedBy({ managed_by: "console" })).toBeUndefined();
  });

  it("says who, with the id where there is no name", () => {
    const ada = { kind: "person", id: "usr_1", name: "Ada" } as Parameters<typeof principalText>[0];
    expect(principalText(ada, "usr_1")).toBe("You");
    expect(principalText(ada, "usr_2")).toBe("Ada");
    expect(principalText(ada, undefined)).toBe("Ada");
    expect(principalText({ ...ada, name: "" }, "usr_2")).toBe("usr_1");
  });

  it("shows a state, source, kind or change it does not know as the server's text", () => {
    expect([stateText("live"), stateTone("live")]).toEqual(["Deployed", "ok"]);
    expect([stateText("paused"), stateTone("paused")]).toEqual(["paused", "plain"]);
    expect([stateText("constructor"), stateTone("constructor")]).toEqual(["constructor", "plain"]);
    expect(sourceText("console")).toBe("Console");
    expect(sourceText("rath:sales@1.4.0")).toContain("sales");
    expect(sourceText("rath:sales")).toBe("rath:sales");
    expect(kindText("snapshot")).toBe("snapshot");
    expect(kindText("toString")).toBe("toString");
    expect(changeText("renamed")).toBe("renamed");
  });
});
