// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { sparkSql } from "./assist.ts";

/** The token names of `text` under the Spark dialect, with the text each one covers. */
function tokens(text: string): [string, string][] {
  const out: [string, string][] = [];
  sparkSql.language.parser.parse(text).iterate({
    enter: (n) => {
      if (n.node.firstChild === null) out.push([n.name, text.slice(n.from, n.to)]);
    },
  });
  return out;
}

describe("Spark SQL highlighting", () => {
  it("reads a back-quoted name as one identifier, dots included", () => {
    expect(tokens("SELECT `a.b` FROM t")).toContainEqual(["QuotedIdentifier", "`a.b`"]);
  });

  it("reads double quotes as a string, with backslash escapes", () => {
    expect(tokens('SELECT "x\\"y"')).toContainEqual(["String", '"x\\"y"']);
  });
});
