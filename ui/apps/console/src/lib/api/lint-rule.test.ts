// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// TA5.6: the lint rule that keeps `fetch` and `EventSource` inside the one wrapper module actually fires.
import { ESLint } from "eslint";
import { beforeAll, describe, expect, it } from "vitest";

const eslint = new ESLint();

async function ruleIds(code: string, filePath: string): Promise<string[]> {
  const [result] = await eslint.lintText(code, { filePath });
  return (result?.messages ?? []).map((m) => m.ruleId ?? "");
}

describe("network lint rule", () => {
  // The first lint loads the config, typescript-eslint and the Svelte plugin (about 6 s on the CI runner, under
  // 1 s on a laptop): do it once here with its own limit, so each test below times only the rule.
  beforeAll(async () => {
    await eslint.lintText("export {};\n", { filePath: "src/routes/warm.ts" });
  }, 60_000);

  it("refuses fetch, window.fetch and EventSource outside the client", async () => {
    const ids = await ruleIds(
      'export const a = fetch("/x");\nexport const b = window.fetch("/x");\nexport const c = new EventSource("/e");\n',
      "src/routes/page.ts",
    );
    expect(ids.filter((i) => i.startsWith("no-restricted"))).toHaveLength(3);
  });

  it("refuses XMLHttpRequest, sendBeacon, self.fetch and storage in any form", async () => {
    const cases = [
      "export const a = new XMLHttpRequest();",
      'navigator.sendBeacon("/x");',
      'export const b = self.fetch("/x");',
      'window.localStorage.setItem("k", "v");',
      'localStorage.setItem("k", "v");',
      'sessionStorage["k"] = "v";',
      'globalThis.localStorage.setItem("k", "v");',
      'self.sessionStorage.setItem("k", "v");',
    ];
    for (const code of cases) {
      const ids = await ruleIds(`${code}\n`, "src/routes/page.ts");
      expect(
        ids.filter((i) => i.startsWith("no-restricted")),
        code,
      ).not.toHaveLength(0);
    }
  });

  it("asks for a default branch in a switch", async () => {
    const ids = await ruleIds(
      'export function f(k: string) {\n  switch (k) {\n    case "a":\n      return 1;\n  }\n  return 0;\n}\n',
      "src/routes/page.ts",
    );
    expect(ids).toContain("default-case");
  });

  it("refuses string-to-code paths and {@html} (security CI for 0.1)", async () => {
    const cases: [string, string, string][] = [
      ['eval("1");\n', "src/routes/page.ts", "no-eval"],
      ['setTimeout("f()", 1);\n', "src/routes/page.ts", "no-implied-eval"],
      ['export const f = new Function("return 1");\n', "src/routes/page.ts", "no-new-func"],
      ['export const u = "javascript:void(0)";\n', "src/routes/page.ts", "no-script-url"],
      [
        '<script lang="ts">\n  let h = "<b>x</b>";\n</script>\n\n{@html h}\n',
        "src/routes/Page.svelte",
        "svelte/no-at-html-tags",
      ],
    ];
    for (const [code, filePath, rule] of cases) {
      expect(await ruleIds(code, filePath), code).toContain(rule);
    }
  });

  it("allows fetch in the client module", async () => {
    const ids = await ruleIds('export const a = fetch("/x");\n', "src/lib/api/client.ts");
    expect(ids.filter((i) => i.startsWith("no-restricted"))).toHaveLength(0);
  });
});
