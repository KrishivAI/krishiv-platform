// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The licence header of the generated API types (`cargo xtask licence-headers`): openapi-typescript writes its own
// comment first, so `gen:api` puts the two header lines above it, as gen-messages.js does for
// `src/lib/i18n/gen/*.ts`. Usage: node scripts/gen-api-header.js <file>; a file that has the header is left as it is.
import { readFileSync, writeFileSync } from "node:fs";

const HEADER = "// SPDX-License-Identifier: AGPL-3.0-only\n// Copyright 2026 Krishiv authors\n";

const file = process.argv[2];
if (!file) {
  console.error("usage: node scripts/gen-api-header.js <file>");
  process.exit(2);
}
const text = readFileSync(file, "utf8");
if (!text.startsWith(HEADER)) writeFileSync(file, HEADER + text);
