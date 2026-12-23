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
    expect(levelsOf("schema")).toEqual(["use", "manage"]);
    expect(levelsOf("compute")).toEqual(["use", "manage"]);
    expect(levelsOf("function")).toEqual(["use", "manage"]);
    expect(levelsOf("something_new")).toEqual([]);
  });

  it("uses a compute with RUN and a schema with USE", () => {
    expect(verbsOf("compute", "use")).toEqual(["RUN"]);
    expect(verbsOf("schema", "use")).toEqual(["USE"]);
  });

  it("gives an agent no write, no manage and no secret", () => {
    expect(agentLevels("job")).toEqual(["view", "run"]);
    expect(agentLevels("compute")).toEqual(["use"]);
    expect(agentLevels("secret")).toEqual([]);
  });

  it("reads the strongest level whose verbs are all held", () => {
    expect(levelOf("job", ["READ"])).toBe("view");
    expect(levelOf("job", ["RUN", "READ"])).toBe("run");
    expect(levelOf("job", ["READ", "RUN", "WRITE"])).toBe("edit");
    // WRITE without RUN is not the whole of "edit" on a job, but it is on a table.
    expect(levelOf("job", ["READ", "WRITE"])).toBe("view");
    expect(levelOf("table", ["READ", "WRITE"])).toBe("edit");
    expect(levelOf("table", ["MANAGE"])).toBe("manage");
    expect(levelOf("table", ["WRITE"])).toBeUndefined();
    expect(levelOf("schema", ["CREATE"])).toBeUndefined();
    expect(levelOf("something_new", ["MANAGE"])).toBeUndefined();
  });

  it("grants what is missing and removes what is too much", () => {
    expect(difference("job", ["READ"], "edit")).toEqual({ grant: ["RUN", "WRITE"], remove: [] });
    expect(difference("job", ["READ", "RUN", "WRITE"], "view")).toEqual({ grant: [], remove: ["RUN", "WRITE"] });
    expect(difference("table", ["MANAGE"], "view")).toEqual({ grant: ["READ"], remove: ["MANAGE"] });
    expect(difference("schema", ["USE", "CREATE"], "manage")).toEqual({ grant: ["MANAGE"], remove: [] });
  });

  it("reads the kind of a reference", () => {
    expect(kindOf("table/tbl_1")).toBe("table");
  });
});
