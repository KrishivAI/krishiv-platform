// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// TA5.2's test, kept as U6's policy gate: the fallback page's start script runs under the production header with
// no violation, the frame's JavaScript stays within U5's 90 KB, and platformd's serving rules hold.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import { expect, test, type Page } from "@playwright/test";
import { BUSY_HOME } from "./home-stubs";
import { stubApi } from "./stubs";

const HOME_BUDGET_BYTES = (90 + 40) * 1024; // U5: the frame and Home's own, gzip

/** Collects console errors, page errors and CSP violations for one page. */
function watch(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") problems.push(`console: ${m.text()}`);
  });
  page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
  return problems;
}

async function violations(page: Page): Promise<string[]> {
  return page.evaluate(() => (window as unknown as { __cspViolations: string[] }).__cspViolations);
}

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    const seen: string[] = [];
    (window as unknown as { __cspViolations: string[] }).__cspViolations = seen;
    document.addEventListener("securitypolicyviolation", (e) =>
      seen.push(`${e.violatedDirective} ${e.blockedURI} ${e.sourceFile}:${e.lineNumber}`),
    );
  });
});

/** The policy, directive by directive (TA5.2, TA5.12, TA5.13): any directive wider than this list fails. */
function expectedPolicy(): Record<string, string[]> {
  const { "script-src": hashes } = JSON.parse(readFileSync("build/csp-script-hashes.json", "utf8")) as {
    "script-src": string[];
  };
  return {
    "default-src": ["'none'"],
    "script-src": ["'self'", ...hashes],
    "style-src": ["'self'"],
    "img-src": ["'self'", "blob:"],
    "font-src": ["'self'"],
    // The object store's public origin from the server's configuration (playwright.config.ts), nothing else.
    "connect-src": ["'self'", "http://store.test:9000"],
    "manifest-src": ["'self'"],
    "worker-src": ["'self'"],
    "frame-src": ["'none'"],
    "frame-ancestors": ["'none'"],
    "base-uri": ["'none'"],
    "form-action": ["'self'"],
    "object-src": ["'none'"],
  };
}

/** The header's directives by name; a repeated name fails (a browser keeps the first, so a later one would hide it). */
function parsePolicy(header: string): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const [name, ...values] of header
    .split(";")
    .map((d) => d.trim().split(/\s+/))
    .filter((d) => d[0])) {
    const key = (name ?? "").toLowerCase();
    if (key in out) throw new Error(`directive ${key} appears twice in the policy header`);
    out[key] = values;
  }
  return out;
}

test("the start script runs under the production header with no violation", async ({ page }) => {
  const problems = watch(page);
  await stubApi(page, { "GET /api/v1/org/workspaces": { json: { items: [] } } });
  const response = await page.goto("/");
  expect(response?.status()).toBe(200);
  expect(parsePolicy(response?.headers()["content-security-policy"] ?? "")).toEqual(expectedPolicy());
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No workspace yet");
  expect(await violations(page)).toEqual([]);
  expect(problems).toEqual([]);
});

test("a deep link loads every chunk and renders the one error page, with no violation", async ({ page }) => {
  const problems = watch(page);
  const failed: string[] = [];
  page.on("requestfailed", (r) => failed.push(`${r.url()} ${r.failure()?.errorText}`));
  page.on("response", (r) => {
    const type = r.request().resourceType();
    if ((type === "script" || type === "stylesheet") && r.status() >= 400) failed.push(`${r.status()} ${r.url()}`);
  });
  const response = await page.goto("/w/acme/no-such-page?tab=x");
  expect(response?.status()).toBe(200);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
  await page.waitForLoadState("networkidle");
  expect(failed).toEqual([]);
  expect(await violations(page)).toEqual([]);
  expect(problems).toEqual([]);
});

test("a client-side navigation announces the page with the announcer visually hidden", async ({ page }) => {
  const problems = watch(page);
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  // Sign-out is a full page load; a link the router follows in the page is a client navigation.
  await page.evaluate(() => {
    const a = document.createElement("a");
    a.href = "/device?code=WDJB-MJHT";
    a.textContent = "device";
    document.body.append(a);
    a.click();
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Confirm the sign-in from your terminal");
  const announcer = page.locator("#svelte-announcer");
  await expect(announcer).toHaveText("Confirm the sign-in from your terminal · Krishiv Console");
  const box = await announcer.boundingBox();
  expect(box?.width).toBeLessThanOrEqual(1);
  expect(box?.height).toBeLessThanOrEqual(1);
  expect(await violations(page)).toEqual([]);
  expect(problems).toEqual([]);
});

// The frame alone (90 KB) is held by scripts/check-budgets.js: here Home's content has loaded too.
test("Home's JavaScript, with the frame, is within U5's 130 KB (gzip)", async ({ page }) => {
  const scripts: string[] = [];
  page.on("response", (r) => {
    if (r.request().resourceType() === "script") scripts.push(new URL(r.url()).pathname);
  });
  const stubs = await stubApi(page, BUSY_HOME);
  await page.goto("/w/acme");
  // Home's part loads last. Under load the page can be quiet before it asks for its code, and a count then is short.
  await expect(page.getByRole("heading", { name: "Continue" })).toBeVisible();
  await stubs.idle();
  expect(scripts.length).toBeGreaterThan(0);
  let total = 0;
  const rows: string[] = [];
  for (const path of new Set(scripts)) {
    const size = gzipSync(readFileSync(join("build", path)), { level: 9 }).length;
    total += size;
    rows.push(`${size}\t${path}`);
  }
  console.log(`Home JS ${total} B gzip (budget ${HOME_BUDGET_BYTES})\n${rows.join("\n")}`);
  expect(total).toBeLessThanOrEqual(HOME_BUDGET_BYTES);
});

test("serving rules: missing chunk 404, API JSON 404, fallback 200, immutable cached", async ({ request }) => {
  const chunk = await request.get("/_app/immutable/chunks/missing-0000.js");
  expect(chunk.status()).toBe(404);
  expect(chunk.headers()["content-type"]).not.toContain("text/html");

  const api = await request.get("/api/v1/no-such-route");
  expect(api.status()).toBe(404);
  expect(api.headers()["content-type"]).toContain("application/json");

  const deep = await request.get("/org/settings");
  expect(deep.status()).toBe(200);
  expect(deep.headers()["cache-control"]).toBe("no-cache");
  expect(await deep.text()).toBe(readFileSync("build/fallback.html", "utf8"));

  const html = readFileSync("build/fallback.html", "utf8");
  const asset = html.match(/\/_app\/immutable\/[^"]+\.js/)?.[0];
  expect(asset).toBeTruthy();
  const cached = await request.get(asset ?? "");
  expect(cached.status()).toBe(200);
  expect(cached.headers()["cache-control"]).toContain("immutable");
});
