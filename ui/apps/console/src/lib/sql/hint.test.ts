// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import * as m from "#lib/i18n/gen/sqlhints.ts";
import { errorHint } from "./hint.ts";

describe("the hint of an error class", () => {
  it.each([
    ["REQUIRES_SINGLE_PART_NAMESPACE", m.namespace()],
    ["KRISHIV_CATALOG_FAILURE", m.catalogFailure()],
    ["KRISHIV_COMPUTE_MEMBER_LOST", m.computeLost()],
    ["KRISHIV_COMPUTE_STOPPED", m.computeLost()],
    ["KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY", m.memory()],
    ["KRISHIV_QUERY_TIMEOUT", m.limit()],
    ["INSUFFICIENT_PERMISSIONS", m.access()],
    ["KRISHIV_INSUFFICIENT_PERMISSIONS", m.access()],
    ["FAILED_READ_FILE", m.storage()],
    ["KRISHIV_SPILL_FILE_CORRUPT", m.storage()],
    ["INTERNAL_ERROR_NETWORK", m.network()],
    ["INTERNAL_ERROR_SHUFFLE", m.network()],
    ["STREAMING_SHUFFLE_WRITER_CONNECTION_TIMEOUT", m.network()],
    ["TABLE_OR_VIEW_NOT_FOUND", m.notFound()],
    ["SCHEMA_NOT_FOUND", m.notFound()],
    ["COLUMN_NOT_FOUND", m.statement()],
    ["DIVIDE_BY_ZERO", m.data()],
    ["INTERVAL_DIVIDED_BY_ZERO", m.data()],
    ["ARITHMETIC_OVERFLOW", m.data()],
    ["CAST_INVALID_INPUT", m.data()],
    ["PARSE_SYNTAX_ERROR", m.statement()],
    ["UNRESOLVED_COLUMN.WITH_SUGGESTION", m.statement()],
  ])("%s", (errorClass, hint) => {
    expect(errorHint(errorClass)).toBe(hint);
  });

  it("puts the narrow internal errors before the wide one", () => {
    expect(errorHint("INTERNAL_ERROR_MEMORY")).toBe(m.memory());
    expect(errorHint("INTERNAL_ERROR_STORAGE")).toBe(m.storage());
    expect(errorHint("INTERNAL_ERROR_BROADCAST")).toBe(m.internal());
  });

  it("gives the advice on table names to no other missing thing", () => {
    expect(errorHint("PATH_NOT_FOUND")).toBeUndefined();
    expect(errorHint("DATA_SOURCE_NOT_FOUND")).toBeUndefined();
  });

  it("has none for a class it does not know, or no class", () => {
    expect(errorHint("SOMETHING_NEW")).toBeUndefined();
    expect(errorHint("")).toBeUndefined();
    expect(errorHint(null)).toBeUndefined();
    expect(errorHint(undefined)).toBeUndefined();
  });
});
