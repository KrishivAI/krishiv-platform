// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A volume's Files: rename, move, delete, Undo and versions.
import { expect, test, type Page } from "@playwright/test";
import { fitsEverywhere } from "./widths";
import { axe, VOL, FILES_API, uuid, entry, VOLUME, openVolume, sentTo } from "./catalog-page";

async function rowAction(page: Page, name: string, action: string) {
  await page.getByRole("button", { name: `More actions: ${name}`, exact: true }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

test.describe("data in", () => {
  // The file actions' answers; a path is one encoded segment.
  const AT = `${FILES_API}/readme.txt`;

  const README = entry("readme.txt", 5);

  const CHANGED = {
    status: 409,
    json: {
      error: {
        code: "conflict",
        class: "KRISHIV_FILE_CHANGED",
        message: "The file changed since you read it.",
        hint: "Read it again.",
        support_id: "stub-409",
      },
    },
  };

  // Another file is at the new path: the same class, with the path in its details.
  const TAKEN = {
    status: 409,
    json: {
      error: {
        code: "conflict",
        class: "KRISHIV_FILE_CHANGED",
        message: "Another file is at `notes.txt`.",
        hint: "Nothing was moved.",
        details: { taken: "notes.txt" },
        support_id: "stub-409",
      },
    },
  };

  const BROKEN = {
    status: 503,
    json: { error: { code: "unavailable", class: "unavailable", message: "Try again.", support_id: "stub-503" } },
  };

  // Someone else wrote the file: every listing from now on has it 2 KiB long, at a newer version.
  const NEWER = { ...README, size: 2048, version: uuid(111), modified_at: "2026-12-12T10:30:00Z" };

  const writtenMeanwhile = (page: Page) =>
    page.route(
      (u) => u.pathname === FILES_API,
      (route) => route.fulfill({ json: { files: [NEWER] } }),
    );

  const inList = (page: Page, text: string) =>
    expect(page.getByRole("list", { name: "Files", includeHidden: true })).toContainText(text);

  const saved = (n: number, day: string) => ({
    version: `s${n}`,
    kind: "save",
    current: false,
    committed_at: `2026-12-${day}T09:00:00Z`,
    size: n,
    written_by: { kind: "user", id: "usr_ana", name: "Ana" },
  });

  const GONE = {
    file_id: README.file_id,
    version: uuid(900),
    deleted_at: "2026-12-12T09:00:00Z",
    versions: [saved(7, "11")],
    more_versions: false,
  };

  test("a file is renamed at the version seen; the folder is read again", async ({ page }) => {
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${AT}:move`]: { json: { moved: 1, file: entry("notes.txt", 5) } },
    });
    const before = stubs.listed.length;
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    const go = dialog.getByRole("button", { name: "Move" });
    await expect(dialog.getByLabel("New path in this volume")).toHaveValue("readme.txt");
    await expect(go).toBeDisabled();
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await go.click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is now at notes.txt" })).toBeVisible();
    await expect(dialog).toHaveCount(0);
    const [sent, ...more] = sentTo(stubs, `${AT}:move`);
    expect(more).toEqual([]);
    expect(sent?.postDataJSON()).toEqual({ to: "notes.txt", if_version: README.version });
    expect(sent?.headers()["idempotency-key"]).toBeTruthy();
    await expect.poll(() => stubs.listed.length).toBeGreaterThan(before);
  });

  test("a folder moves with every file in it, without a version", async ({ page }) => {
    const path = `${FILES_API}/incoming%2F:move`;
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${path}`]: { json: { moved: 3 } } });
    await rowAction(page, "incoming", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("archive");
    await dialog.getByRole("button", { name: "Move" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Moved 3 files to archive/" })).toBeVisible();
    expect(sentTo(stubs, path).map((r) => r.postDataJSON())).toEqual([{ to: "archive/" }]);
  });

  test("a move to a path that is taken stays in its dialog with the server's reason, and reads the folder again", async ({
    page,
  }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${AT}:move`]: TAKEN });
    const before = stubs.listed.length;
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await dialog.getByRole("button", { name: "Move" }).click();
    // The file is as it was, so the refusal is about something else: the server's sentence says what.
    await expect(dialog.getByRole("alert")).toHaveText("Another file is at `notes.txt`. Nothing was moved.");
    await expect(dialog.getByLabel("New path in this volume")).toHaveValue("notes.txt");
    await expect(dialog.getByRole("button", { name: "Move" })).toBeEnabled();
    expect(stubs.listed.length).toBeGreaterThan(before);
    await fitsEverywhere(page, dialog, { modal: true });
  });

  test("a folder's move that a taken path stops offers no Retry: it would stop there again", async ({ page }) => {
    await openVolume(page, { ...VOLUME, [`POST ${FILES_API}/incoming%2F:move`]: TAKEN });
    await rowAction(page, "incoming", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("archive");
    await dialog.getByRole("button", { name: "Move" }).click();
    await expect(dialog.getByRole("alert")).toContainText("Another file is at `notes.txt`.");
    await expect(dialog.getByRole("button", { name: "Move" })).toBeEnabled();
    await expect(dialog.getByRole("button", { name: "Retry" })).toHaveCount(0);
  });

  test("a rename of a file that changed moves nothing and says so; a second try names the version now shown", async ({
    page,
  }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${AT}:move`]: CHANGED });
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByText("5 bytes, modified Dec 11, 2026, 9:00 AM")).toBeVisible();
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await writtenMeanwhile(page);
    const go = dialog.getByRole("button", { name: "Move" });
    await go.click();
    await expect(dialog.getByRole("alert")).toHaveText("Changed since you opened it");
    await expect(dialog.getByText("2 KiB, modified Dec 12, 2026, 10:30 AM")).toBeVisible();
    expect(sentTo(stubs, `${AT}:move`)).toHaveLength(1);
    await go.click();
    await expect.poll(() => sentTo(stubs, `${AT}:move`).length).toBe(2);
    expect(sentTo(stubs, `${AT}:move`).map((r) => r.postDataJSON())).toEqual([
      { to: "notes.txt", if_version: README.version },
      { to: "notes.txt", if_version: NEWER.version },
    ]);
  });

  test("after any other error a second try still names the version the person saw", async ({ page }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${AT}:move`]: BROKEN });
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await writtenMeanwhile(page);
    const go = dialog.getByRole("button", { name: "Move" });
    await go.click();
    await expect(dialog.getByRole("alert")).toHaveText("Try again.");
    await inList(page, "2 KiB");
    await expect(dialog.getByText("5 bytes, modified Dec 11, 2026, 9:00 AM")).toBeVisible();
    await go.click();
    await expect
      .poll(() => sentTo(stubs, `${AT}:move`).map((r) => (r.postDataJSON() as { if_version: string }).if_version))
      .toEqual([README.version, README.version]);
  });

  test("a path the server would refuse is said on its field and not sent; its own refusal shows there too", async ({
    page,
  }) => {
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${AT}:move`]: {
        status: 400,
        json: {
          error: {
            code: "invalid_request",
            class: "KRISHIV_FILE_PATH_INVALID",
            message: "The path is not valid.",
            support_id: "stub-400",
          },
        },
      },
    });
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    const field = dialog.getByLabel("New path in this volume");
    const go = dialog.getByRole("button", { name: "Move" });
    await field.fill(".versions/a");
    await expect(field).toHaveAccessibleDescription(
      "The folders .versions and .staging are kept for the volume itself.",
    );
    await expect(go).toBeDisabled();
    await axe(page);
    await field.fill("notes.txt");
    await expect(field).toHaveAttribute("aria-invalid", "false");
    expect(sentTo(stubs, `${AT}:move`)).toEqual([]);
    await go.click();
    await expect(field).toHaveAccessibleDescription("The path is not valid.");
    await expect(field).toHaveAttribute("aria-invalid", "true");
  });

  test("a folder of more than 1,000 files moves in parts; Retry goes on after a file changed", async ({ page }) => {
    const folder = `${FILES_API}/incoming%2F:move`;
    const big = {
      status: 409,
      json: {
        error: {
          code: "conflict",
          class: "KRISHIV_FOLDER_TOO_LARGE_TO_MOVE",
          message: "The folder has more than 1000 files.",
          support_id: "stub-409",
        },
      },
    };
    const day = (n: number) => `${FILES_API}/incoming%2Fday${n}%2F:move`;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${folder}`]: big,
      [`POST ${day(1)}`]: { json: { moved: 1000 } },
      [`POST ${day(2)}`]: [CHANGED, { json: { moved: 1 } }],
    });
    let left = ["incoming/day1/", "incoming/day2/"];
    await page.route(
      (u) => u.pathname === FILES_API && u.searchParams.get("prefix") === "incoming/",
      (route) => route.fulfill({ json: { files: [], folders: left } }),
    );
    await rowAction(page, "incoming", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("archive");
    await dialog.getByRole("button", { name: "Move" }).click();
    await expect(dialog.getByRole("alert")).toHaveText(
      "Stopped after 1,000 files: The file changed since you read it. Read it again.",
    );
    left = ["incoming/day2/"];
    await dialog.getByRole("button", { name: "Retry" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Moved 1 file to archive/" })).toBeVisible();
    expect(sentTo(stubs, day(1)).map((r) => r.postDataJSON())).toEqual([{ to: "archive/day1/" }]);
    expect(sentTo(stubs, day(2)).map((r) => r.postDataJSON())).toEqual([
      { to: "archive/day2/" },
      { to: "archive/day2/" },
    ]);
  });

  test("a delete of a file that changed deletes nothing, says so and reads the folder again", async ({ page }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`DELETE ${AT}`]: CHANGED });
    await writtenMeanwhile(page);
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("alert")).toHaveText("readme.txt was not deleted: changed since you opened it");
    await inList(page, "2 KiB");
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.method === "DELETE")).toHaveLength(1);
  });

  test("a folder's page keeps an Undo for each delete, and leaves them behind", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`POST ${FILES_API}/incoming%2F:move`]: { json: { moved: 3 } },
    });
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("button", { name: "Undo" })).toBeVisible();
    await rowAction(page, "incoming", "Rename or move");
    await page.getByRole("dialog").getByLabel("New path in this volume").fill("archive");
    await page.getByRole("dialog").getByRole("button", { name: "Move" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Moved 3 files to archive/" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Undo" })).toBeVisible();
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    await expect(page.getByText("Moved 3 files to archive/")).toHaveCount(0);
  });

  test("a delete asks nothing, and Undo brings the same file back", async ({ page }) => {
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [GONE] } },
      [`POST ${AT}:restore`]: { json: README },
    });
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is deleted" })).toBeVisible();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Undo" })).toBeFocused();
    await fitsEverywhere(page, page.getByRole("main"));
    const deleted = stubs.sent.filter((s) => s.method === "DELETE");
    expect(deleted.map((s) => new URL(s.request.url()).searchParams.get("if_version"))).toEqual([README.version]);
    await page.getByRole("button", { name: "Undo" }).click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is back" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    expect(sentTo(stubs, `${AT}:restore`).map((r) => r.postDataJSON())).toEqual([
      { version: "s7", if_version: GONE.version, file_id: GONE.file_id },
    ]);
  });

  test("Undo says so when the volume holds no version of the file", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [{ ...GONE, versions: [] }] } },
    });
    await rowAction(page, "readme.txt", "Delete");
    await page.getByRole("button", { name: "Undo" }).click();
    await expect(page.getByRole("alert")).toHaveText(
      "readme.txt cannot come back: this volume holds no version of it.",
    );
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
  });

  test("a delete answered after the folder was left puts no Undo in the next one", async ({ page }) => {
    await openVolume(page, VOLUME);
    let answer = () => {};
    const held = new Promise<void>((done) => (answer = done));
    await page.route(
      (u) => u.pathname === AT,
      async (route) => {
        await held;
        await route.fulfill({ json: { file_id: GONE.file_id, version: GONE.version } });
      },
    );
    await rowAction(page, "readme.txt", "Delete");
    await page.getByRole("button", { name: "incoming", exact: true }).click();
    await inList(page, "a.csv");
    const answered = page.waitForResponse((r) => r.request().method() === "DELETE");
    const reread = page.waitForResponse((r) => new URL(r.url()).pathname === FILES_API);
    answer();
    await answered;
    // The folder is read again after the answer was handled.
    await reread;
    await expect(page.getByText("readme.txt is deleted")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
  });

  test("a delete that fails takes the line of what was done before it away", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: BROKEN,
      [`POST ${FILES_API}/incoming%2F:move`]: { json: { moved: 3 } },
    });
    await rowAction(page, "incoming", "Rename or move");
    await page.getByRole("dialog").getByLabel("New path in this volume").fill("archive");
    await page.getByRole("dialog").getByRole("button", { name: "Move" }).click();
    await expect(page.getByText("Moved 3 files to archive/")).toBeVisible();
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("alert")).toHaveText("readme.txt was not deleted. Try again.");
    await expect(page.getByText("Moved 3 files to archive/")).toHaveCount(0);
  });

  test("in a volume that keeps no versions a delete asks first, and has no Undo", async ({ page }) => {
    const details = { kind: "managed", versions: false };
    const object = `GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/${VOL}` as const;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [object]: { json: { ...(VOLUME[object] as { json: object }).json, details } },
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
    });
    const deletes = () => stubs.sent.filter((s) => s.method === "DELETE").length;
    await rowAction(page, "readme.txt", "Delete");
    const dialog = page.getByRole("dialog", { name: "Delete readme.txt?" });
    await expect(dialog).toContainText("This volume keeps no versions, so the file cannot be brought back.");
    await axe(page);
    await fitsEverywhere(page, dialog, { modal: true });
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    expect(deletes()).toBe(0);
    await rowAction(page, "readme.txt", "Delete");
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is deleted" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    expect(deletes()).toBe(1);
  });

  test("Undo waits for a busy file; when it cannot come back, its deleted versions are one click away", async ({
    page,
  }) => {
    const busy = {
      status: 409,
      json: {
        error: { code: "conflict", class: "KRISHIV_FILE_BUSY", message: "The file is busy.", support_id: "stub-409" },
      },
    };
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [GONE] } },
      [`POST ${AT}:restore`]: [busy, busy, CHANGED],
    });
    await rowAction(page, "readme.txt", "Delete");
    await page.getByRole("button", { name: "Undo" }).click();
    await expect(page.getByRole("button", { name: "Restoring…" })).toBeDisabled();
    await expect(page.getByRole("alert")).toHaveText(
      "readme.txt could not come back. The file changed since you read it. Read it again.",
    );
    expect(sentTo(stubs, `${AT}:restore`)).toHaveLength(3);
    await page.getByRole("button", { name: "Show its deleted versions" }).click();
    const dialog = page.getByRole("dialog", { name: "Restore a deleted file" });
    await expect(dialog.getByLabel("The file's path in this volume")).toHaveValue("readme.txt");
    await expect(dialog.getByRole("button", { name: /^Bring back the file deleted / })).toHaveCount(1);
  });

  test("a file's versions: the newest is the file as it is, an older one is put back", async ({ page }) => {
    const outside = { ...saved(3, "09"), version: "x3HL4kqtJvjVBH40N", kind: "outside", written_by: undefined };
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${AT}/versions`]: { json: { versions: [{ ...saved(110, "11"), current: true }, saved(5, "10"), outside] } },
      [`POST ${AT}:restore`]: { json: README },
    });
    await rowAction(page, "readme.txt", "Versions");
    const dialog = page.getByRole("dialog", { name: "Versions of readme.txt" });
    const rows = dialog.getByRole("table").getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1).getByRole("button")).toHaveCount(0);
    await expect(rows.nth(1).getByText("Current", { exact: true })).toBeVisible();
    await expect(dialog.getByText("Current", { exact: true })).toHaveCount(1);
    await axe(page);
    await fitsEverywhere(page, dialog, { modal: true });
    await rows
      .nth(2)
      .getByRole("button", { name: /^Restore the version of / })
      .click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is back to its version of" })).toBeVisible();
    await expect(dialog).toHaveCount(0);
    expect(sentTo(stubs, `${AT}:restore`).map((r) => r.postDataJSON())).toEqual([
      { version: "s5", if_version: README.version },
    ]);
  });

  test("when the current version is not held, every version listed can be restored", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`GET ${AT}/versions`]: { json: { versions: [saved(5, "10"), saved(3, "09")] } },
    });
    await rowAction(page, "readme.txt", "Versions");
    const dialog = page.getByRole("dialog", { name: "Versions of readme.txt" });
    await expect(dialog.getByRole("button", { name: /^Restore the version of / })).toHaveCount(2);
    await expect(dialog.getByText("Current", { exact: true })).toHaveCount(0);
  });

  test("a file deleted earlier is found by its path and brought back; one with no version held has no button", async ({
    page,
  }) => {
    const older = { ...GONE, version: uuid(800), deleted_at: "2026-12-01T09:00:00Z", versions: [] };
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [GONE, older] } },
      [`GET ${FILES_API}/none.txt/versions`]: { json: { versions: [], deleted: [] } },
      [`POST ${AT}:restore`]: { json: README },
    });
    await page.getByRole("button", { name: "Restore a deleted file" }).click();
    const dialog = page.getByRole("dialog");
    const path = dialog.getByLabel("The file's path in this volume");
    const find = dialog.getByRole("button", { name: "Find" });
    await expect(find).toBeDisabled();
    await path.fill("none.txt");
    await find.click();
    await expect(dialog.getByText("No file was deleted at none.txt.")).toBeVisible();
    await path.fill("/readme.txt");
    await find.click();
    const rows = dialog.getByRole("table", { name: "Files deleted at readme.txt" }).getByRole("row");
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(2)).toContainText("No version is held");
    await expect(rows.nth(2).getByRole("button")).toHaveCount(0);
    await axe(page);
    await fitsEverywhere(page, dialog, { modal: true });
    await rows
      .nth(1)
      .getByRole("button", { name: /^Bring back the file deleted / })
      .click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is back" })).toBeVisible();
    await expect(dialog).toHaveCount(0);
    expect(sentTo(stubs, `${AT}:restore`).map((r) => r.postDataJSON())).toEqual([
      { version: "s7", if_version: GONE.version, file_id: GONE.file_id },
    ]);
  });
});
