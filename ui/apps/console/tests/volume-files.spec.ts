// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A volume's Files: its folders, uploads and downloads.
import { expect, test, type Page } from "@playwright/test";
import { TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { tabs, VOLUME_PAGE, FILES_API, entry, STORE, ABC_SHA, VOLUME, openVolume, sentTo } from "./catalog-page";

test.describe("data in", () => {
  type PartPut = { headers: Record<string, string>; body: string };
  /** The store: each part `PUT` answered with the next status (200 past the list) and an `ETag` its CORS rules expose
   * (`exposeEtag: false`: one the page cannot read); its preflight allowed. */

  async function store(page: Page, statuses: number[], { exposeEtag = true } = {}) {
    const puts: PartPut[] = [];
    await page.route(`${STORE}/**`, async (route) => {
      const r = route.request();
      const cors = {
        "access-control-allow-origin": (await r.headerValue("origin")) ?? "*",
        "access-control-allow-methods": "PUT",
        "access-control-allow-headers": "x-amz-checksum-sha256",
        ...(exposeEtag ? { "access-control-expose-headers": "ETag" } : {}),
      };
      if (r.method() === "OPTIONS") return route.fulfill({ status: 204, headers: cors });
      puts.push({ headers: await r.allHeaders(), body: r.postData() ?? "" });
      return route.fulfill({
        status: statuses[puts.length - 1] ?? 200,
        headers: { ...cors, etag: `"e${puts.length}"` },
      });
    });
    return puts;
  }

  test("a volume opens on Files: one level, the server's folders, then its files; a folder opens in the address", async ({
    page,
  }) => {
    const stubs = await openVolume(page);
    await expect(tabs(page)).toHaveText(["Files", "Overview", "Access", "Details"]);
    const rows = page.getByRole("list", { name: "Files" }).getByRole("listitem");
    await expect(rows).toHaveCount(2);
    await expect(rows.nth(0)).toContainText("incoming");
    await expect(rows.nth(1)).toContainText("readme.txt");
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
    await expect(rows).toHaveCount(2);
    await expect(rows.nth(0)).toContainText("2026");
    await expect(rows.nth(1)).toContainText("a.csv");
    await expect(rows.nth(1)).toContainText("2 KiB");
    await expect(
      page.getByRole("navigation", { name: "Folder" }).getByRole("button", { name: "incoming", exact: true }),
    ).toBeVisible();
    expect(stubs.listed.map((q) => [q.get("prefix"), q.get("delimiter")])).toEqual([
      [null, "/"],
      ["incoming/", "/"],
    ]);
  });

  test("a long folder is narrowed by the server to the names that start so; opening a folder ends that", async ({
    page,
  }) => {
    const stubs = await openVolume(page);
    await expect(page.getByRole("searchbox", { name: "Name starts with" })).toHaveCount(0);
    const many = Array.from({ length: 12 }, (_, i) => ({ ...entry(`day-${i}.csv`, 10), file_id: `fil_day${i}` }));
    await page.route(
      (u) => u.pathname === FILES_API,
      (route) => {
        const prefix = new URL(route.request().url()).searchParams.get("prefix") ?? "";
        const late = { ...entry("zone.csv", 10), file_id: "fil_zone" };
        if (prefix === "z") return route.fulfill({ json: { files: [late] } });
        if (prefix === "inc") return route.fulfill({ json: { files: [], folders: ["incoming/"] } });
        if (prefix === "")
          return route.fulfill({ json: { files: many, folders: ["incoming/"], next_page_token: "p2" } });
        return route.fallback();
      },
    );
    await page.reload();
    await stubs.settled();
    const find = page.getByRole("searchbox", { name: "Name starts with" });
    const rows = page.getByRole("list", { name: "Files" }).getByRole("listitem");
    await expect(rows).toHaveCount(13);
    // Not on the page read so far: only the server knows it.
    await find.fill("z");
    await expect(rows).toHaveCount(1);
    await expect(rows.nth(0)).toContainText("zone.csv");
    await expect(page).toHaveURL(/\?starts=z$/);
    await expect(find).toBeFocused();
    await find.fill("Z");
    await expect(page.getByText("No name here starts with this")).toBeVisible();
    await page.getByRole("button", { name: "Clear filter" }).click();
    await expect(rows).toHaveCount(13);
    await find.fill("inc");
    await expect(rows).toHaveCount(1);
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
    await expect(rows.nth(1)).toContainText("a.csv");
    await expect(find).toHaveCount(0);
  });

  test("upload a file to a volume: one PUT a part to the store with no cookie, then :complete with its ETag", async ({
    page,
  }) => {
    const puts = await store(page, [200]);
    const stubs = await openVolume(page);
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    const uploads = page.getByRole("list", { name: "Uploads" });
    await expect(uploads).toContainText("Uploaded");
    const [start] = sentTo(stubs, `${FILES_API}:upload`);
    expect(start?.postDataJSON()).toEqual({
      path: "incoming/abc.txt",
      size: 3,
      parts: [{ number: 1, size: 3, sha256: ABC_SHA }],
    });
    expect(start?.headers()["idempotency-key"]).toBeTruthy();
    expect(puts).toHaveLength(1);
    expect(puts[0]?.body).toBe("abc");
    expect(puts[0]?.headers["x-amz-checksum-sha256"]).toBe(ABC_SHA);
    expect(puts[0]?.headers["cookie"]).toBeUndefined();
    expect(puts[0]?.headers["x-krishiv-csrf"]).toBeUndefined();
    const complete = sentTo(stubs, `${FILES_API}:complete`);
    expect(complete.map((r) => r.postDataJSON())).toEqual([{ handle: "fwh_1", parts: [{ number: 1, etag: '"e1"' }] }]);
    expect(complete[0]?.headers()["idempotency-key"]).toBeTruthy();
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(0);
  });

  test("uploads of two choices run one at a time, and one that ends while another folder is open shows in its own", async ({
    page,
  }) => {
    const puts = await store(page, [200, 200]);
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    await page.route(`${STORE}/**`, async (route) => {
      await held;
      await route.fallback();
    });
    const stubs = await openVolume(page);
    const choose = (name: string) =>
      page
        .getByLabel("Upload", { exact: true })
        .setInputFiles({ name, mimeType: "text/plain", buffer: Buffer.from("abc") });
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await choose("one.txt");
    await choose("two.txt");
    const uploads = page.getByRole("list", { name: "Uploads" }).getByRole("listitem");
    await expect(uploads.filter({ hasText: "one.txt" })).toContainText("Uploading, 0 bytes of 3 bytes");
    await expect(uploads.filter({ hasText: "two.txt" })).toContainText("Waiting");
    expect(sentTo(stubs, `${FILES_API}:upload`)).toHaveLength(1);
    await page.getByRole("button", { name: "landing", exact: true }).click();
    const folder = () => stubs.listed.filter((q) => q.get("prefix") === "incoming/").length;
    const before = folder();
    release();
    await expect(uploads.filter({ hasText: "Uploaded" })).toHaveCount(2);
    expect(puts).toHaveLength(2);
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await expect.poll(folder).toBeGreaterThan(before);
  });

  test("an upload is stopped while it is sent: its row goes, :abort is sent, and the next one starts", async ({
    page,
  }) => {
    await page.route(`${STORE}/**`, () => new Promise(() => {}));
    const stubs = await openVolume(page);
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles(
        ["one.txt", "two.txt"].map((name) => ({ name, mimeType: "text/plain", buffer: Buffer.from("abc") })),
      );
    const uploads = page.getByRole("list", { name: "Uploads" });
    await expect(uploads).toContainText("Uploading, 0 bytes of 3 bytes");
    await uploads.getByRole("button", { name: "Stop: one.txt" }).click();
    await expect(uploads.getByRole("listitem")).toHaveCount(1);
    await expect(uploads).not.toContainText("one.txt");
    await expect.poll(() => sentTo(stubs, `${FILES_API}:abort`).length).toBe(1);
    await expect.poll(() => sentTo(stubs, `${FILES_API}:upload`).length).toBe(2);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(0);
  });

  test("an uploaded file that the list shows has no second row", async ({ page }) => {
    await store(page, [200]);
    await openVolume(page);
    await page.route(
      (u) => u.pathname === FILES_API,
      (route) => route.fulfill({ json: { files: [{ ...entry("abc.txt", 3), file_id: "fil_abc" }] } }),
    );
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await expect(page.getByRole("list", { name: "Files" })).toContainText("abc.txt");
    await expect(page.getByRole("list", { name: "Uploads" })).toHaveCount(0);
    await expect(page.getByText("abc.txt is uploaded")).toBeAttached();
  });

  test("a failed upload offers 'Upload again' and sends :abort", async ({ page }) => {
    const puts = await store(page, [503, 200]);
    const stubs = await openVolume(page);
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    const uploads = page.getByRole("list", { name: "Uploads" });
    await expect(uploads).toContainText(
      "The upload stopped (status 503) before the file was stored. Nothing of it was kept.",
    );
    expect(sentTo(stubs, `${FILES_API}:abort`).map((r) => r.postDataJSON())).toEqual([{ handle: "fwh_1" }]);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(0);
    await uploads.getByRole("button", { name: "Upload again" }).click();
    await expect(uploads).toContainText("Uploaded");
    expect(puts).toHaveLength(2);
    expect(sentTo(stubs, `${FILES_API}:upload`)).toHaveLength(2);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(1);
  });

  test("a part whose URL has ended is sent again to a new one from the open upload", async ({ page }) => {
    const puts = await store(page, [403, 200]);
    const opened = `${FILES_API.replace(/files$/, "uploads")}/fwh_1`;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${opened}`]: {
        json: {
          handle: "fwh_1",
          file_id: "fil_2",
          path: "abc.txt",
          expires_at: "2026-12-13T08:00:00Z",
          parts: [{ number: 1, size: 3, sha256: ABC_SHA }],
          stored: [],
          missing: [
            {
              number: 1,
              url: `${STORE}/lake/abc.txt?X-Amz-Signature=new`,
              headers: [["x-amz-checksum-sha256", ABC_SHA]],
            },
          ],
        },
      },
    });
    const again = page.waitForRequest((r) => r.method() === "PUT" && r.url().includes("X-Amz-Signature=new"));
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await again;
    await expect(page.getByRole("list", { name: "Uploads" })).toContainText("Uploaded");
    expect(puts.map((p) => p.body)).toEqual(["abc", "abc"]);
    expect(sentTo(stubs, `${FILES_API}:upload`)).toHaveLength(1);
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(0);
  });

  test("a part left without an answer asks the open upload once, then stops the upload", async ({ page }) => {
    await page.route(`${STORE}/**`, (route) => route.abort("connectionreset"));
    const opened = `${FILES_API.replace(/files$/, "uploads")}/fwh_1`;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${opened}`]: {
        json: {
          handle: "fwh_1",
          file_id: "fil_2",
          path: "abc.txt",
          expires_at: "2026-12-13T08:00:00Z",
          parts: [{ number: 1, size: 3, sha256: ABC_SHA }],
          stored: [],
          missing: [{ number: 1, url: `${STORE}/lake/abc.txt?X-Amz-Signature=new`, headers: [] }],
        },
      },
    });
    const again = page.waitForRequest((r) => r.url().includes("X-Amz-Signature=new"));
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await again;
    await expect(page.getByRole("list", { name: "Uploads" }).getByRole("alert")).toBeVisible();
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(1);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(0);
  });

  test("a part whose ETag the store's CORS rules hide stops the upload and sends :abort", async ({ page }) => {
    const puts = await store(page, [200], { exposeEtag: false });
    const stubs = await openVolume(page);
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await expect(page.getByRole("list", { name: "Uploads" })).toContainText(
      "The storage did not say which part it stored, so the upload stopped and nothing of it was kept. An administrator needs the storage's CORS rules to expose the ETag header.",
    );
    expect(puts).toHaveLength(1);
    expect(sentTo(stubs, `${FILES_API}:abort`).map((r) => r.postDataJSON())).toEqual([{ handle: "fwh_1" }]);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(0);
  });

  test("a refused start shows the server's reason and sends nothing else", async ({ page }) => {
    const puts = await store(page, []);
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${FILES_API}:upload`]: {
        status: 400,
        json: {
          error: {
            code: "KRISHIV_UPLOAD_PLAN_INVALID",
            message: "The parts do not add up to the size.",
            support_id: "stub-400",
          },
        },
      },
    });
    await page
      .getByLabel("Upload", { exact: true })
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await expect(page.getByRole("list", { name: "Uploads" })).toContainText("The parts do not add up to the size.");
    expect(puts).toHaveLength(0);
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(0);
  });

  test("a CSV file's row does not lead to Load data yet: the server cannot load a file", async ({ page }) => {
    test.skip(TABLE_LOADS_SERVED, "the table load routes are served");
    await openVolume(page);
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await page.getByRole("button", { name: "More actions: a.csv" }).click();
    await expect(page.getByRole("menuitem", { name: "Versions" })).toBeVisible();
    await expect(page.locator('main a[href*="__new-table"]')).toHaveCount(0);
  });

  /** `read_file` answered with the next of `answers` (the last one again past the list); the paths asked for, as
   * sent (percent-encoded). */

  async function readFiles(page: Page, answers: { status?: number; json: unknown }[]) {
    const asked: string[] = [];
    await page.route(
      (u) => u.pathname.startsWith(`${FILES_API}/`),
      (route) => {
        asked.push(new URL(route.request().url()).pathname.slice(FILES_API.length + 1));
        const answer = answers[Math.min(asked.length, answers.length) - 1];
        return route.fulfill({ status: answer?.status ?? 200, json: answer?.json });
      },
    );
    return asked;
  }

  test("a file downloads from the store's link, asked for at the click with its path as one segment", async ({
    page,
  }) => {
    const url = `${STORE}/lake/vol_landing/incoming/a.csv?X-Amz-Signature=abc`;
    const downloads: string[] = [];
    await page.route(`${STORE}/**`, (route) => {
      downloads.push(route.request().url());
      return route.fulfill({
        body: "a,b\n",
        headers: { "content-disposition": 'attachment; filename="a.csv"', "content-type": "text/csv" },
      });
    });
    await openVolume(page);
    const asked = await readFiles(page, [{ json: { file: entry("incoming/a.csv", 2048), url } }]);
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    const download = page.waitForEvent("download");
    await page.getByRole("button", { name: "More actions: a.csv" }).click();
    await page.getByRole("menuitem", { name: "Download" }).click();
    expect((await download).suggestedFilename()).toBe("a.csv");
    expect(asked).toEqual(["incoming%2Fa.csv"]);
    expect(downloads).toEqual([url]);
    await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
    await expect(page.getByRole("alert")).toHaveCount(0);
  });

  test("a folder store's 409 says to copy the file with the CLI; a link that is not http(s) is not followed", async ({
    page,
  }) => {
    await openVolume(page);
    await readFiles(page, [
      {
        status: 409,
        json: {
          error: {
            code: "not_ready",
            class: "KRISHIV_FILE_URL_UNAVAILABLE",
            message: "This volume's store has no download links.",
            support_id: "stub-409",
          },
        },
      },
      { json: { file: entry("readme.txt", 5), url: "javascript:alert(1)" } },
    ]);
    await page.getByRole("button", { name: "More actions: readme.txt" }).click();
    await page.getByRole("menuitem", { name: "Download" }).click();
    await expect(page.getByRole("alert")).toHaveText(
      "This volume's storage gives out no download links. Copy the file with krishiv fs cp.",
    );
    await page.getByRole("button", { name: "More actions: readme.txt" }).click();
    await page.getByRole("menuitem", { name: "Download" }).click();
    await expect(page.getByRole("alert")).toHaveText("The server gave a download address the console does not open.");
    await expect(page).toHaveURL(new RegExp(`${VOLUME_PAGE}$`));
  });
});
