// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { kindWord } from "./kinds.ts";

test("a kind reads as words, and one the console does not know stays as it is", () => {
  expect(kindWord("table")).toBe("table");
  expect(kindWord("materialized_view")).toBe("materialized view");
  expect(kindWord("mcp_service")).toBe("MCP service");
  expect(kindWord("something_new")).toBe("something_new");
});
