// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import * as m from "#lib/i18n/gen/sqlhints.ts";
import { reasonOf } from "./reason.ts";

const of = (message: string, cls = "SOMETHING_NEW", placed = false) => reasonOf({ class: cls, message }, placed, "en");

describe("the reason of a failed statement", () => {
  it("is the title, and the suggested names are one question without the general advice", () => {
    expect(
      of(
        "[UNRESOLVED_COLUMN.WITH_SUGGESTION] A column, variable, or function parameter with name `device` cannot be resolved. Did you mean one of the following? [`device_id`, `seen_at`, `gap_hours`]. SQLSTATE: 42703",
        "UNRESOLVED_COLUMN.WITH_SUGGESTION",
      ),
    ).toEqual({
      title: "A column, variable, or function parameter with name `device` cannot be resolved",
      text: "Did you mean device_id, seen_at, or gap_hours?",
      hint: undefined,
    });
  });

  it("writes a qualified name without backquotes, and one that needs them with them", () => {
    const text = (list: string) => of(`No such column. Did you mean one of the following? [${list}].`)?.text;
    expect(text("`d`.`id`, `gap hours`")).toBe("Did you mean d.id or `gap hours`?");
    expect(text("`a, b`")).toBe("Did you mean `a, b`?");
    // Not a list of names: the engine's own words stay.
    expect(text("something")).toBe("Did you mean one of the following? [something].");
  });

  it("keeps the rest of the message below the title, and the advice of the class only without one", () => {
    expect(
      of(
        "The table or view `a. B`.`t` cannot be found. Verify the spelling.\nSearch path: x.",
        "TABLE_OR_VIEW_NOT_FOUND",
      ),
    ).toEqual({
      title: "The table or view `a. B`.`t` cannot be found",
      text: "Verify the spelling.\nSearch path: x.",
      hint: undefined,
    });
    expect(of("The table `t` cannot be found.", "TABLE_OR_VIEW_NOT_FOUND")?.hint).toBe(m.notFound());
    // A larger compute is what the engine does not say.
    expect(of("No memory is left. 2 GB were asked for.", "KRISHIV_JOIN_PARTITION_TOO_LARGE")?.hint).toBe(m.memory());
    // A place is no advice.
    expect(of("No such table. (line 1, pos 9)", "TABLE_OR_VIEW_NOT_FOUND")?.hint).toBe(m.notFound());
    expect(reasonOf({ class: "TABLE_OR_VIEW_NOT_FOUND", message: "No.", hint: "Ask." }, false)?.hint).toBe("Ask.");
  });

  it.each([
    "The value '1.5. A' of the type \"STRING\" cannot be cast",
    "It's a value, e.g. `x`, that cannot be read",
    "Cannot read main.fleet.devices at version 1.2",
    "An open `quote. And more text",
  ])("leaves a message whole that has no second sentence: %s", (message) => {
    expect(of(message)).toEqual({ title: message, text: undefined, hint: undefined });
  });

  it("drops the parser's line only where the page names it", () => {
    const message = "[PARSE_SYNTAX_ERROR] Syntax error at or near 'FORM'. SQLSTATE: 42601 (line 1, pos 9)";
    expect(of(message, "PARSE_SYNTAX_ERROR", true)?.title).toBe("Syntax error at or near 'FORM'");
    expect(of(message, "PARSE_SYNTAX_ERROR")?.text).toBe("(line 1, pos 9)");
  });

  it("is nothing without a message", () => {
    expect(of("  ")).toBeUndefined();
    expect(reasonOf({ class: "X" }, true)).toBeUndefined();
  });
});
