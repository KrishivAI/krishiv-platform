// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { agentLevels, difference, kindOf, levelOf, levelsOf, verbsOf } from "./levels.ts";

describe("levels", () => {
  it("offers each kind only the levels it has", () => {
    expect(levelsOf("job")).toEqual(["view", "run", "edit", "manage"]);
    expect(levelsOf("table")).toEqual(["view", "edit", "manage"]);
    expect(levelsOf("dashboard")).toEqual(["view", "edit", "manage"]);
    expect(levelsOf("view")).toEqual(["view", "manage"]);
    expect(levelsOf("materialized_view")).toEqual(["view", "run", "manage"]);
    expect(levelsOf("schema")).toEqual(["use", "view", "manage"]);
    expect(levelsOf("workspace")).toEqual(["use", "manage"]);
    expect(levelsOf("compute")).toEqual(["use", "manage"]);
    expect(levelsOf("function")).toEqual(["use", "manage"]);
    expect(levelsOf("something_new")).toEqual([]);
  });

  it("uses a compute with RUN and a schema with USE", () => {
    expect(verbsOf("compute", "use")).toEqual(["RUN"]);
    expect(verbsOf("schema", "use")).toEqual(["USE"]);
  });

  it("views a schema or a catalog with USE and READ, and a tag with READ alone", () => {
    for (const kind of ["schema", "catalog", "foreign_catalog"]) expect(verbsOf(kind, "view")).toEqual(["USE", "READ"]);
    expect(verbsOf("tag", "view")).toEqual(["READ"]);
    expect(levelOf("schema", ["USE"])).toBe("use");
    expect(levelOf("schema", ["READ", "USE"])).toBe("view");
    // READ without USE opens nothing: no level stands for it.
    expect(levelOf("schema", ["READ"])).toBeUndefined();
  });

  it("gives an agent no write, no manage and no secret", () => {
    expect(agentLevels("job")).toEqual(["view", "run"]);
    expect(agentLevels("compute")).toEqual(["use"]);
    expect(agentLevels("schema")).toEqual(["use", "view"]);
    expect(agentLevels("secret")).toEqual([]);
  });

  it("reads the level that is exactly the verbs held", () => {
    expect(levelOf("job", ["READ"])).toBe("view");
    expect(levelOf("job", ["RUN", "READ"])).toBe("run");
    expect(levelOf("job", ["READ", "RUN", "WRITE"])).toBe("edit");
    // WRITE without RUN is no level of a job: "view" would hide the WRITE. On a table it is the whole of "edit".
    expect(levelOf("job", ["READ", "WRITE"])).toBeUndefined();
    expect(levelOf("table", ["READ", "WRITE"])).toBe("edit");
    expect(levelOf("table", ["MANAGE"])).toBe("manage");
    expect(levelOf("table", ["READ", "MANAGE"])).toBe("manage");
    // The USE that comes from a schema or a catalog does nothing on a table.
    expect(levelOf("table", ["USE", "READ"])).toBe("view");
    expect(levelOf("table", ["USE"])).toBeUndefined();
    expect(levelOf("table", ["WRITE"])).toBeUndefined();
    expect(levelOf("schema", ["CREATE"])).toBeUndefined();
    expect(levelOf("something_new", ["MANAGE"])).toBeUndefined();
  });

  it("grants what is missing and removes what is too much", () => {
    expect(difference("job", ["READ"], "edit")).toEqual({ grant: ["RUN", "WRITE"], remove: [] });
    expect(difference("job", ["READ", "RUN", "WRITE"], "view")).toEqual({ grant: [], remove: ["RUN", "WRITE"] });
    expect(difference("table", ["MANAGE"], "view")).toEqual({ grant: ["READ"], remove: ["MANAGE"] });
    expect(difference("schema", ["USE", "CREATE"], "manage")).toEqual({
      grant: ["READ", "MANAGE"],
      remove: [],
    });
    expect(difference("schema", ["USE", "CREATE"], "view")).toEqual({ grant: ["READ"], remove: [] });
    expect(difference("schema", ["USE", "READ"], "use")).toEqual({ grant: [], remove: ["READ"] });
  });

  it("reads the kind of a reference", () => {
    expect(kindOf("table/tbl_1")).toBe("table");
  });
});
