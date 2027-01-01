// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  assignBody,
  assignProblems,
  assignRefusal,
  COLUMN_MAX,
  kindText,
  pick,
  placeText,
  removeRefusal,
  targetOf,
  targets,
} from "./assign.ts";

const LEVEL = { allowed_values: ["public", "internal"] };
const PLAIN = { allowed_values: [] };
const draft = { object: "main.sales.order", column: "", value: "public" };
const table = { kind: "table", id: "tbl_1", name: "main.sales.order" };
const volume = { kind: "volume", id: "vol_1", name: "main.sales.order" };
const refused = (status: number, code = "x") =>
  new ApiError(status, { code, message: "the server's words", request_id: "req_1" } as never);

describe("what a tag can be on", () => {
  it("keeps only the kinds that take a tag", () => {
    const found = ["table", "function", "metric_view", "volume"].map((kind) => ({
      id: kind,
      kind,
      full_name: "a.b.c",
    }));
    expect(targets(found).map((t) => t.kind)).toEqual(["table", "volume"]);
  });
  it("reads the kind and id of an assignment, and gives the id of one without a name", () => {
    expect(targetOf({ object: "table/tbl_1", name: "order" })).toEqual({ kind: "table", id: "tbl_1", name: "order" });
    expect(targetOf({ object: "table/tbl_1" }).name).toBe("tbl_1");
  });
  it("says a kind it does not know as the server gave it", () => {
    expect(kindText("streaming_table")).toBe("Streaming table");
    expect(kindText("shelf")).toBe("shelf");
  });
  it("names a column in its table", () => {
    expect(placeText("order", "email")).toBe("email in order");
    expect(placeText("order")).toBe("order");
  });
});

describe("the form", () => {
  it("asks for a name and one of the tag's values", () => {
    expect(assignProblems(draft, LEVEL)).toEqual({});
    expect(Object.keys(assignProblems({ object: " ", column: "", value: "" }, LEVEL))).toEqual(["object", "value"]);
    expect(assignProblems({ ...draft, value: "gone" }, LEVEL).value).toBeTruthy();
    expect(assignProblems({ ...draft, value: "" }, PLAIN)).toEqual({});
  });
  it("counts a column's name in characters and refuses control characters", () => {
    expect(assignProblems({ ...draft, column: "😀".repeat(COLUMN_MAX) }, LEVEL)).toEqual({});
    expect(assignProblems({ ...draft, column: "a".repeat(COLUMN_MAX + 1) }, LEVEL).column).toContain("255");
    expect(assignProblems({ ...draft, column: "a\u0007b" }, LEVEL).column).toContain("control");
  });
  it("sends a value only for a tag with values, and a column only when typed", () => {
    expect(assignBody(draft, LEVEL)).toEqual({ value: "public" });
    expect(assignBody({ ...draft, column: " email " }, PLAIN)).toEqual({ column: "email" });
  });
  it("sends the column of an assignment that is there as it is stored", () => {
    expect(assignBody({ ...draft, column: " email " }, LEVEL, { column: " email " })).toEqual({
      column: " email ",
      value: "public",
    });
  });
  it("picks the one object the name means, or says what is wrong", () => {
    expect(pick([table], "", "email")).toEqual(table);
    expect(pick([], "", "")).toHaveProperty("object");
    expect(pick([table, volume], "", "")).toHaveProperty("which");
    expect(pick([table, volume], "vol_1", "")).toEqual(volume);
    expect(pick([table, volume], "vol_1", "email")).toHaveProperty("column");
  });
});

describe("refusals", () => {
  it("says what the server refused", () => {
    expect(assignRefusal(refused(403), "team", "order")).toContain("the right to manage that data");
    expect(assignRefusal(refused(404), "team", "order")).toContain("does not exist any more");
    expect(assignRefusal(refused(400), "team", "order")).toContain("the server's words");
    expect(removeRefusal(refused(403), "team", "order")).toContain("the right to manage that data");
    expect(removeRefusal(refused(409), "team", "order")).toContain("the server's words");
  });
  it("does not say a lost answer changed nothing", () => {
    for (const error of [new TypeError("network"), refused(502)]) {
      expect(assignRefusal(error, "team", "order")).toContain("may or may not be on the data");
      expect(removeRefusal(error, "team", "order")).toContain("may or may not still be on");
    }
  });
});
