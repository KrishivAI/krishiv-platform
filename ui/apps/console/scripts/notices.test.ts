// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { collect, licenceFile, noticeFile, packageDir, render } from "./notices.js";

describe("packageDir", () => {
  it("takes the package after the last node_modules segment", () => {
    expect(packageDir("/r/node_modules/.pnpm/svelte@5.0.0/node_modules/svelte/src/index.js")).toBe(
      "/r/node_modules/.pnpm/svelte@5.0.0/node_modules/svelte",
    );
  });
  it("keeps a scope", () => {
    expect(packageDir("/r/node_modules/@codemirror/view/dist/index.js")).toBe("/r/node_modules/@codemirror/view");
  });
  it("drops a virtual prefix and a query", () => {
    expect(packageDir("\0/r/node_modules/clsx/dist/clsx.mjs?commonjs-proxy")).toBe("/r/node_modules/clsx");
  });
  it("is undefined for our code, the pnpm store root and a bare scope", () => {
    expect(packageDir("/r/apps/console/src/lib/nav.ts")).toBeUndefined();
    expect(packageDir("\0vite/preload-helper.js")).toBeUndefined();
    expect(packageDir("/r/node_modules/.pnpm/lock.yaml")).toBeUndefined();
    expect(packageDir("/r/node_modules/@scope")).toBeUndefined();
    expect(packageDir("/r/node_modules/clsx")).toBeUndefined();
  });
});

describe("licenceFile", () => {
  it("finds either spelling and COPYING, any case, the shortest first", () => {
    expect(licenceFile(["README.md", "LICENSE-APACHE", "LICENSE", "package.json"])).toBe("LICENSE");
    expect(licenceFile(["licence.txt"])).toBe("licence.txt");
    expect(licenceFile(["COPYING"])).toBe("COPYING");
    expect(licenceFile(["LICENSE.md", "LICENSE-MIT"])).toBe("LICENSE.md");
  });
  it("is undefined without one", () => {
    expect(licenceFile(["README.md", "licensed.js", "package.json"])).toBeUndefined();
  });
});

describe("render", () => {
  const a = { name: "b-pkg", version: "1.0.0", licence: "MIT", text: "MIT text\r\n\n" };
  const b = { name: "@a/pkg", version: "2.0.0", licence: "ISC", text: "ISC text" };
  it("lists packages sorted, then each block with its licence text", () => {
    const text = render([a, b]);
    expect(text).toContain("2 packages:\n  @a/pkg 2.0.0 (ISC)\n  b-pkg 1.0.0 (MIT)\n");
    expect(text.indexOf("@a/pkg 2.0.0\nLicense: ISC\n\nISC text")).toBeLessThan(
      text.indexOf("b-pkg 1.0.0\nLicense: MIT\n\nMIT text\n"),
    );
    expect(text).not.toContain("\r");
    expect(text.endsWith("MIT text\n")).toBe(true);
  });
  it("does not depend on the input order", () => {
    expect(render([a, b])).toBe(render([b, a]));
  });
});

describe("noticeFile", () => {
  it("finds NOTICE with or without an extension, and nothing else", () => {
    expect(noticeFile(["LICENSE", "NOTICE", "NOTICE.txt"])).toBe("NOTICE");
    expect(noticeFile(["notice.md"])).toBe("notice.md");
    expect(noticeFile(["NOTICES-OLD", "LICENSE"])).toBeUndefined();
  });
});

describe("render with a NOTICE and fonts", () => {
  it("carries a package's NOTICE after its licence, and the fonts' licence after the packages", () => {
    const text = render(
      [{ name: "apache-pkg", version: "1.0.0", licence: "Apache-2.0", text: "Apache text", notice: "Copyright Acme" }],
      [{ files: ["a.woff2", "b.woff2"], text: "OFL text\n" }],
    );
    expect(text).toContain("Fonts:\n  a.woff2\n  b.woff2\n");
    expect(text).toContain("License: Apache-2.0\n\nApache text\n\nNOTICE:\n\nCopyright Acme");
    expect(text.endsWith("Fonts: a.woff2, b.woff2\n\nOFL text\n")).toBe(true);
  });
});

// `collect` over a bundle as Vite hands it to `generateBundle`, with packages and fonts on disk.
describe("collect", () => {
  const root = mkdtempSync(join(tmpdir(), "notices-"));
  afterAll(() => rmSync(root, { recursive: true, force: true }));
  const pkg = (name: string, files: Record<string, string>) => {
    const dir = join(root, "node_modules", name);
    mkdirSync(dir, { recursive: true });
    for (const [f, text] of Object.entries(files)) writeFileSync(join(dir, f), text);
    return dir;
  };
  pkg("apache-pkg", {
    "package.json": JSON.stringify({ name: "apache-pkg", version: "1.0.0", license: "Apache-2.0" }),
    LICENSE: "Apache text",
    NOTICE: "Copyright Acme",
  });
  pkg("mit-pkg", {
    "package.json": JSON.stringify({ name: "mit-pkg", version: "2.0.0", license: "MIT" }),
    LICENSE: "MIT",
  });
  pkg("bare-pkg", { "package.json": JSON.stringify({ name: "bare-pkg", version: "3.0.0", license: "MIT" }) });
  mkdirSync(join(root, "src/fonts"), { recursive: true });
  writeFileSync(join(root, "src/fonts/LICENSE.txt"), "OFL text");
  mkdirSync(join(root, "src/bare"), { recursive: true });
  const chunk = (...ids: [string, number][]) => ({
    type: "chunk",
    modules: Object.fromEntries(ids.map(([id, renderedLength]) => [id, { renderedLength }])),
  });
  const font = (fileName: string, source: string) => ({ type: "asset", fileName, originalFileNames: [source] });
  const mod = (name: string) => join(root, "node_modules", name, "index.js");

  it("names shipped packages with their NOTICE and the fonts with the licence beside them", () => {
    const out = collect(
      {
        a: chunk([mod("apache-pkg"), 10], [mod("mit-pkg"), 5], [mod("bare-pkg"), 0], [join(root, "src/app.ts"), 9]),
        b: font("assets/x.abc.woff2", "src/fonts/x.woff2"),
        c: font("assets/y.def.woff2", "src/fonts/y.woff2"),
        d: { type: "asset", fileName: "assets/app.css", originalFileNames: ["src/app.css"] },
      },
      root,
    );
    expect(out.problems).toEqual([]);
    expect(out.notices.map((n) => [n.name, n.notice])).toEqual([
      ["apache-pkg", "Copyright Acme"],
      ["mit-pkg", undefined],
    ]);
    expect(out.fonts).toEqual([{ files: ["x.woff2", "y.woff2"], text: "OFL text" }]);
  });

  it("names what is missing: a package's licence file, a font's licence, an unknown virtual module", () => {
    const out = collect(
      {
        a: chunk([mod("bare-pkg"), 3], ["\0unknown/helper.js", 4]),
        b: font("assets/z.woff2", "src/bare/z.woff2"),
      },
      root,
    );
    expect(out.problems).toEqual([
      "bare-pkg 3.0.0: no licence file",
      "fonts z.woff2: no licence file beside them",
      'unknown virtual module "\\u0000unknown/helper.js" has code',
    ]);
  });
});
