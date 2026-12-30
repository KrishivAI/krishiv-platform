// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the specs of the SQL page share: a scripted statements API and the page opened on it.
import { expect, type Page, type Route } from "@playwright/test";
import { NOW, stubApi, type Overrides } from "./stubs";

export type Json = Record<string, unknown>;

export const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";

const STATEMENTS = /\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/statements(\/[^/:]+)?(\/result|:cancel)?$/;

export const statement = (state: string, extra: Json = {}): Json => ({
  id: "st-1",
  state,
  compute: "default",
  submitted_at: NOW,
  ...extra,
});

export const COLUMNS = [
  { name: "device_id", type: "string" },
  { name: "region", type: "string" },
  { name: "late_readings", type: "bigint" },
];

export const ROWS = [
  ["dev-04417", "eu-west", "312"],
  ["dev-07730", null, "201"],
  ["dev-03302", "ap-south", "9223372036854775807"],
];

/**
 * The statement routes with a script: `state()` answers the statement's reads (the test moves it on), `run`,
 * `cancel` and `result` answer their calls; every call is kept for the test to check.
 */

export type Script = {
  run?: () => Json;
  /** The run's POST is refused with this. */
  refuse?: { status: number; json: Json };
  state?: () => Json;
  cancel?: () => Json;
  result?: (token: string | null) => { status?: number; json: Json };
  /** The run's POST answers only once this settles (a submission still on its way). */
  holdRun?: Promise<void>;
};

export async function statements(page: Page, script: Script) {
  const calls: { method: string; path: string; body?: Json; headers: Record<string, string>; at: number }[] = [];
  await page.route(
    (url) => STATEMENTS.test(url.pathname),
    async (route: Route) => {
      const req = route.request();
      const url = new URL(req.url());
      const body = req.postData() ? (JSON.parse(req.postData() ?? "{}") as Json) : undefined;
      calls.push({
        method: req.method(),
        path: url.pathname + url.search,
        body,
        headers: req.headers(),
        at: Date.now(),
      });
      const [, id, verb] = STATEMENTS.exec(url.pathname) ?? [];
      if (req.method() === "POST" && !id) {
        if (script.holdRun) await script.holdRun;
        if (script.refuse) return route.fulfill(script.refuse);
        return route.fulfill({ json: script.run?.() ?? statement("running") });
      }
      if (req.method() === "POST" && verb === ":cancel")
        return route.fulfill({ json: script.cancel?.() ?? statement("cancelled") });
      if (verb === "/result" && url.searchParams.has("download")) {
        const csv = url.searchParams.get("download") === "csv";
        return route.fulfill({
          contentType: csv ? "text/csv" : "application/vnd.apache.parquet",
          headers: { "Content-Disposition": "attachment" },
          // Not a real Parquet file: the console never reads the body, it only hands it to the browser.
          body: csv ? "device_id,region,late_readings\ndev-04417,eu-west,312\n" : "placeholder for a Parquet file",
        });
      }
      if (verb === "/result") {
        const r = script.result?.(url.searchParams.get("page_token")) ?? { json: { columns: COLUMNS, rows: ROWS } };
        return route.fulfill({ status: r.status ?? 200, json: r.json });
      }
      return route.fulfill({ json: script.state?.() ?? statement("succeeded", { row_count: 3, elapsed_ms: 1400 }) });
    },
  );
  return calls;
}

/** Opens the editor; the statement routes are registered after the stubs, so they answer first (Playwright tries
 * the newest route first). Returns the statement calls. */

export async function open(page: Page, script: Script = {}, overrides: Overrides = {}) {
  const stubs = await stubApi(page, overrides);
  const calls = await statements(page, script);
  await page.goto("/w/acme/sql");
  await stubs.settled();
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toBeVisible();
  return calls;
}

export async function typeSql(page: Page, text: string) {
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText(text);
}

export function gate(): { held: Promise<void>; open: () => void } {
  let open = () => {};
  const held = new Promise<void>((r) => (open = r));
  return { held, open };
}
