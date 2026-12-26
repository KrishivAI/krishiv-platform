// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What to do about a failed statement, in one line, from its error class alone. The server's diagnosis
// (`krishiv-platform-records/src/diagnosis.rs`) also reads the run, so it can name a cause this cannot, such as a compute
// that ran out of memory. A class with no honest advice has no hint.
import * as m from "#lib/i18n/gen/sqlhints.ts";

/** First match wins, so a narrow pattern stands before the wide one that also covers it. */
const HINTS: readonly (readonly [RegExp, () => string])[] = [
  [/^REQUIRES_SINGLE_PART_NAMESPACE$/, m.namespace],
  [/^KRISHIV_CATALOG_FAILURE$/, m.catalogFailure],
  [/^KRISHIV_COMPUTE_(MEMBER_LOST|STOPPED)$/, m.computeLost],
  [/_OUT_OF_MEMORY$|^(KRISHIV_JOIN_PARTITION_TOO_LARGE|UNABLE_TO_ACQUIRE_MEMORY|INTERNAL_ERROR_MEMORY)$/, m.memory],
  [/^KRISHIV_QUERY_(TIMEOUT|SCAN_LIMIT|RESULT_LIMIT)$/, m.limit],
  [/^(KRISHIV_)?INSUFFICIENT_PERMISSIONS$/, m.access],
  [
    /^(KRISHIV_OBJECT_STORE_REQUEST_FAILED|KRISHIV_SPILL_(IO_ERROR|FILE_CORRUPT)|INTERNAL_ERROR_STORAGE|FAILED_READ_FILE)$/,
    m.storage,
  ],
  [/^(INTERNAL_ERROR_NETWORK|INTERNAL_ERROR_SHUFFLE|STREAMING_SHUFFLE_WRITER_CONNECTION_TIMEOUT)$/, m.network],
  [/^INTERNAL_ERROR/, m.internal],
  [/^(TABLE|VIEW|TABLE_OR_VIEW|SCHEMA|CATALOG)_NOT_FOUND$/, m.notFound],
  [/^(INTERVAL_)?DIVIDED?_BY_ZERO$|^(ARITHMETIC|DATETIME)_OVERFLOW$|^NUMERIC_VALUE_OUT_OF_RANGE$/, m.data],
  [/^(CAST_|CANNOT_PARSE_)/, m.data],
  [/^(PARSE_SYNTAX_ERROR|COLUMN_NOT_FOUND)$|^(UNRESOLVED_|DATATYPE_MISMATCH|AMBIGUOUS_)/, m.statement],
];

/** The hint of an error class; a subclass (`CLASS.SUBCLASS`) has its class's. */
export function errorHint(errorClass: string | null | undefined): string | undefined {
  const main = errorClass?.split(".", 1)[0];
  return main ? HINTS.find(([pattern]) => pattern.test(main))?.[1]() : undefined;
}
