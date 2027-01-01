// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { UploadFailed } from "#lib/catalog/files.ts";
import { emptyNotebook, nameTaken, notebookPath } from "./create.ts";
import { parseNotebook } from "./model.ts";

describe("notebookPath", () => {
  it.each([
    ["daily", "daily.ipynb"],
    ["  daily  ", "daily.ipynb"],
    ["daily.ipynb", "daily.ipynb"],
    ["Daily.IPYNB", "Daily.IPYNB"],
    ["reports/daily", "reports/daily.ipynb"],
    ["/reports/daily", "reports/daily.ipynb"],
    ["v1.2", "v1.2.ipynb"],
    ["reports/.ipynb", "reports/.ipynb.ipynb"],
    ["reports/", "reports/"],
  ])("%j is %j", (typed, path) => expect(notebookPath(typed)).toBe(path));

  it.each(["", "   ", "/", ".ipynb"])("%j names nothing", (typed) => expect(notebookPath(typed)).toBeUndefined());
});

it("a new notebook is a file the page can open, with one empty SQL cell", () => {
  const nb = parseNotebook(emptyNotebook());
  expect(nb.cells.map((c) => [c.kind, c.source])).toEqual([["sql", ""]]);
  expect(nb.readOnly).toBeFalsy();
});

it("only a conflict says that the name is taken", () => {
  const refused = (status: number) =>
    new UploadFailed("start", new ApiError(status, { code: "x", message: "x" } as never), status);
  expect(nameTaken(refused(409))).toBe(true);
  expect(nameTaken(refused(403))).toBe(false);
  expect(nameTaken(new Error("409"))).toBe(false);
});
