// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
import { readFileSync, writeFileSync } from "node:fs";

const file = process.argv[2];
const header = "// SPDX-License-Identifier: Apache-2.0\n// Copyright 2026 Krishiv AI\n";
writeFileSync(file, header + readFileSync(file, "utf8"));
