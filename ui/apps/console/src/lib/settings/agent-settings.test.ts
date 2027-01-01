// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { type AgentSettingsAnswer, withCompute } from "./agent-settings.ts";

const READ: AgentSettingsAnswer = {
  mcp_enabled: false,
  mcp_data_tools: "metadata_only",
  approval_expiry_seconds: 86_400,
  default_mcp_compute: null,
  defaults: { max_result_rows: 500 },
  person_tool_calls_per_minute: 30,
  version: 2,
};

test("another compute is sent with everything else as it was read, without the version", () => {
  const { version, ...rest } = READ;
  expect(version).toBe(2);
  expect(withCompute(READ, "cmp-2")).toEqual({ ...rest, default_mcp_compute: "cmp-2" });
});

test("no compute is sent as null, not left out", () => {
  expect(withCompute({ ...READ, default_mcp_compute: "cmp-2" }, "")).toHaveProperty("default_mcp_compute", null);
});
