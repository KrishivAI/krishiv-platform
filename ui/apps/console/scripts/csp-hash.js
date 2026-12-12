// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// TA5.2 (a): read the inline start script(s) SvelteKit wrote into the fallback page, hash each with SHA-256 and
// write the hashes to `csp-script-hashes.json` beside the assets. platformd reads that file at start-up and sends
// `script-src 'self' 'sha256-...'`. The build fails if the page holds an inline style or an inline handler, since
// the policy allows neither (UI13).
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const dir = process.argv[2] ?? "build";
const page = readFileSync(join(dir, "fallback.html"), "utf8");

const hashes = [];
for (const m of page.matchAll(/<script(\s[^>]*)?>([\s\S]*?)<\/script>/g)) {
  const attrs = m[1] ?? "";
  if (/\ssrc\s*=/.test(attrs)) continue;
  hashes.push(`'sha256-${createHash("sha256").update(m[2], "utf8").digest("base64")}'`);
}
const problems = [];
if (hashes.length !== 1)
  problems.push(`${hashes.length} inline scripts where SvelteKit writes one start script: re-check TA5.2`);
if (/<style[\s>]/i.test(page)) problems.push("an inline <style> element");
if (/\sstyle\s*=/i.test(page)) problems.push("a style= attribute");
if (/\son[a-z]+\s*=/i.test(page)) problems.push("an inline event handler");
if (problems.length > 0) {
  console.error(`fallback.html breaks the console policy: ${problems.join("; ")}`);
  process.exit(1);
}
writeFileSync(join(dir, "csp-script-hashes.json"), `${JSON.stringify({ "script-src": hashes }, null, 2)}\n`);
console.log(`csp-script-hashes.json: ${hashes.join(" ")}`);
