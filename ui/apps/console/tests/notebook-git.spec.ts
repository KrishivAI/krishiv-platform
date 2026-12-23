// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The notebook page's Git panel: offered only for a notebook in a working copy; a commit names the chosen files and a
// push follows; one operation at a time; a pull's conflicts are opened side by side, settled and committed whole;
// edits are written before an operation; a file the operation rewrote is read again, one that is gone is said.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page, type Route } from "@playwright/test";
import { GIT_SERVED } from "../src/lib/notebooks/served";
import { NB_FILE, NOTEBOOK, relayNotebook, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";

// playwright.git.config.ts runs these on a build with the panel on.
test.skip(!GIT_SERVED && !process.env.KRISHIV_TEST_GIT_SERVED, "the git-copies routes are not served yet");

type Json = Record<string, unknown>;
const WS = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const COPY = "gco_shop";
const COPIES = `/api/v1/w/${WS}/git-copies`;
const MINE = `/k/git/${COPY}/mine`;
const THEIRS = `/k/git/${COPY}/theirs`;
const NB = "reports/late devices.ipynb";

const copyOf = (over: Json = {}): Json => ({
  id: COPY,
  repo_url: "https://git.example.com/acme/shop.git",
  branch: "main",
  folder: "shop",
  ahead: 0,
  behind: 0,
  merging: false,
  changes: [
    { path: NB, change: "changed" },
    { path: "lib/clean.py", change: "added" },
  ],
  changes_total: 2,
  conflicts: [],
  status_at: "2026-12-18T09:00:00Z",
  ...over,
});
const conflictOf = (state: string): Json => ({
  path: NB,
  state,
  mine: { size: 300, relay_path: MINE },
  theirs: { size: 300, relay_path: THEIRS },
});

type Git = {
  copy: Json;
  /** The actions asked for, as `commit` with its body, in order. */
  asked: { action: string; body: Json }[];
  /** What the next operations end with, by action: an error, and what the copy becomes when they are done. */
  ends: Record<string, { error?: Json; copy?: Json }>;
  /** Answers the next start of an action with this error. */
  refuse: Record<string, Json>;
  /** While set, operations stay running. */
  hold: boolean;
  token: number;
  /** The branch has no such notebook. */
  gone: boolean;
  puts: number;
};

async function open(page: Page, copy = copyOf(), path = `git/shop/${NB}`): Promise<Git> {
  const git: Git = { copy, asked: [], ends: {}, refuse: {}, hold: false, token: 1, gone: false, puts: 0 };
  const stubs = await stubApi(page);
  await page.route(
    (url) => url.pathname === `/api/v1/w/${WS}/notebook-tickets`,
    (route) =>
      route.fulfill({ json: { ticket: "nbt-1", right: "edit", generation: 3, expires_at: "2099-12-13T18:00:00Z" } }),
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}`,
    (route) => {
      if (route.request().method() === "PUT") {
        git.puts++;
        return route.fulfill({ json: { version_token: `v${++git.token}` } });
      }
      if (git.gone) return route.fulfill({ status: 404, json: { error: { code: "not_found", message: "No file" } } });
      return route.fulfill({ json: { ...relayNotebook(`v${git.token}`), path } });
    },
  );
  await page.route(
    (url) => url.pathname === MINE || url.pathname === THEIRS,
    (route) => {
      const source = new URL(route.request().url()).pathname === MINE ? "SELECT 'mine'" : "SELECT 'theirs'";
      return route.fulfill({ json: { ...NOTEBOOK, cells: [{ cell_type: "code", metadata: {}, source }] } });
    },
  );
  let now: { id: string; kind: string } | undefined;
  await page.route(
    (url) => url.pathname.startsWith(COPIES),
    async (route: Route) => {
      const req = route.request();
      const rest = new URL(req.url()).pathname.slice(COPIES.length);
      if (rest === "") return route.fulfill({ json: { copies: [git.copy] } });
      if (rest === `/${COPY}`) return route.fulfill({ json: git.copy });
      const op = (state: string, more: Json = {}) => ({
        ...now,
        state,
        started_at: "2026-12-18T09:00:00Z",
        ...more,
      });
      if (rest.startsWith(`/${COPY}/operations/`)) {
        if (git.hold) return route.fulfill({ json: op("running") });
        const end = git.ends[now?.kind ?? ""] ?? {};
        if (end.copy) git.copy = end.copy;
        return route.fulfill({ json: end.error ? op("failed", { error: end.error }) : op("done") });
      }
      const action = rest.slice(`/${COPY}:`.length);
      const body = JSON.parse(req.postData() ?? "{}") as Json;
      git.asked.push({ action, body });
      const refused = git.refuse[action];
      if (refused) return route.fulfill({ status: 409, json: { error: refused } });
      if (action === "resolve") {
        const settled = conflictOf(body.take as string);
        git.copy = { ...git.copy, conflicts: [settled] };
        return route.fulfill({ json: settled });
      }
      now = { id: `gop_${git.asked.length}`, kind: action.replace("-", "_") };
      return route.fulfill({ status: 202, json: op("queued") });
    },
  );
  await page.goto(`/w/acme/notebooks/${NB_FILE}`);
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toBeVisible();
  return git;
}

const panel = (page: Page) => page.getByRole("region", { name: "Git", exact: true });
async function showPanel(page: Page): Promise<void> {
  await page.getByRole("button", { name: "More notebook actions" }).click();
  await page.getByRole("menuitem", { name: "Git" }).click();
  await expect(panel(page).getByText("Branch main")).toBeVisible();
}
/**
 * Opens the panel and waits for the check that opening starts (an empty status line is hidden); `asked` then holds only
 * what the test asks for.
 */
async function openPanel(page: Page, git: Git): Promise<void> {
  await showPanel(page);
  await expect.poll(() => git.asked.map((a) => a.action)).toEqual(["status"]);
  await expect(panel(page).getByRole("status")).toHaveCount(0);
  git.asked.length = 0;
}
const press = (page: Page, name: string) => panel(page).getByRole("button", { name, exact: true }).click();
async function axeProblems(page: Page) {
  const { violations } = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"])
    .analyze();
  return violations.map((v) => ({ id: v.id, nodes: v.nodes.map((n) => n.target.join(" ")) }));
}

test("only a notebook in a working copy offers Git", async ({ page }) => {
  await open(page, copyOf(), NB);
  await page.getByRole("button", { name: "More notebook actions" }).click();
  await expect(page.getByRole("menuitem", { name: "Versions" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Git" })).toHaveCount(0);
});

test("opening the panel checks the files once: what changed is listed and the open notebook chosen", async ({
  page,
}) => {
  const git = await open(page, copyOf({ changes: [], changes_total: 0, status_at: undefined }));
  git.hold = true;
  await showPanel(page);
  const p = panel(page);
  await expect(p.getByRole("status")).toHaveText("Reading the changes…");
  await expect(p.getByRole("checkbox", { name: NB })).toHaveCount(0);
  git.ends.status = { copy: copyOf() };
  git.hold = false;
  await expect(p.getByRole("checkbox", { name: NB })).toBeChecked();
  await expect(p.getByRole("checkbox", { name: "lib/clean.py" })).not.toBeChecked();
  await expect(p.getByRole("status")).toHaveCount(0);
  expect(git.asked.map((a) => a.action)).toEqual(["status"]);
});

test("opening the panel during an operation follows it and starts no check", async ({ page }) => {
  const operation = { id: "gop_7", kind: "push", state: "running", started_at: "2026-12-18T09:00:00Z" };
  const git = await open(page, copyOf({ ahead: 1, operation }));
  git.hold = true;
  await showPanel(page);
  await expect(panel(page).getByRole("status")).toHaveText("Pushing…");
  git.copy = copyOf();
  git.hold = false;
  await expect(panel(page).getByRole("status")).toHaveCount(0);
  await expect(panel(page).getByText("Level with the remote")).toBeVisible();
  expect(git.asked).toEqual([]);
});

test("a commit names the chosen files, says outputs stay out, and a push follows", async ({ page }) => {
  const git = await open(page);
  await openPanel(page, git);
  const p = panel(page);
  await expect(p.getByText("Notebooks are committed without their outputs.")).toBeVisible();
  // The open notebook is chosen already, the other file is not.
  await expect(p.getByRole("checkbox", { name: NB })).toBeChecked();
  await expect(p.getByRole("checkbox", { name: "lib/clean.py" })).not.toBeChecked();
  await expect(p.getByRole("button", { name: "Push" })).toBeDisabled();
  expect(await axeProblems(page)).toEqual([]);

  await press(page, "Commit");
  await expect(p.getByRole("alert")).toHaveText("Write a commit message.");
  await expect(p.getByLabel("Commit message")).toBeFocused();
  expect(git.asked).toEqual([]);

  git.ends.commit = {
    copy: copyOf({ ahead: 1, changes: [{ path: "lib/clean.py", change: "added" }], changes_total: 1 }),
  };
  await p.getByLabel("Commit message").fill("Late devices by week");
  await press(page, "Commit");
  await expect(p.getByRole("status")).toHaveText("Committed.");
  expect(git.asked).toEqual([{ action: "commit", body: { message: "Late devices by week", paths: [NB] } }]);
  await expect(p.getByLabel("Commit message")).toHaveValue("");
  await expect(p.getByText("1 commit to push")).toBeVisible();

  git.ends.push = { copy: copyOf({ changes: [], changes_total: 0 }) };
  await press(page, "Push");
  await expect(p.getByRole("status")).toHaveText("Pushed.");
  await expect(p.getByText("Level with the remote")).toBeVisible();
});

test("a second operation during a push says that another one is running", async ({ page }) => {
  const git = await open(page, copyOf({ ahead: 1 }));
  await openPanel(page, git);
  git.hold = true;
  await press(page, "Push");
  await expect(panel(page).getByRole("status")).toHaveText("Pushing…");
  await press(page, "Pull");
  await expect(panel(page).getByRole("alert")).toContainText("Another Git operation is running.");
  expect(git.asked.map((a) => a.action)).toEqual(["push"]);
  git.hold = false;
  await expect(panel(page).getByRole("status")).toHaveText("Pushed.");

  // Started in another tab: the server refuses, with the same words.
  git.refuse.pull = { code: "KRISHIV_GIT_OPERATION_RUNNING", message: "busy" };
  await press(page, "Pull");
  await expect(panel(page).getByRole("alert")).toContainText("Another Git operation is running.");
});

test("a pull's conflict is opened, settled with theirs and committed whole", async ({ page }) => {
  const git = await open(page);
  await openPanel(page, git);
  const p = panel(page);
  const merge = copyOf({ merging: true, behind: 2, changes: [{ path: NB, change: "changed" }], changes_total: 1 });
  git.ends.pull = { copy: { ...merge, conflicts: [conflictOf("unsettled")] } };
  await press(page, "Pull");
  await expect(p.getByRole("status")).toHaveText("Pulled, with conflicts to settle.");
  // The button that was pressed is gone in a merge.
  await expect(p.getByRole("heading", { level: 2, name: "Git" })).toBeFocused();
  await expect(p.getByRole("button", { name: "Pull" })).toHaveCount(0);
  const conflicts = p.getByRole("region", { name: "Conflicts" });
  await expect(conflicts.getByText("Not settled")).toBeVisible();

  await p.getByLabel("Commit message").fill("Merge main");
  await press(page, "Commit the merge");
  await expect(p.getByRole("alert")).toContainText("Settle 1 file first");
  await expect(p.getByRole("alert")).toContainText(NB);
  expect(git.asked.map((a) => a.action)).toEqual(["pull"]);

  await press(page, `Open both versions of ${NB}`);
  await expect(conflicts.getByRole("region", { name: "Mine" })).toHaveText("SELECT 'mine'");
  await expect(conflicts.getByRole("region", { name: "Theirs" })).toHaveText("SELECT 'theirs'");
  expect(await axeProblems(page)).toEqual([]);

  await press(page, `Take theirs: ${NB}`);
  await expect(conflicts.getByText("Every file is settled.")).toBeVisible();
  git.ends.commit = { copy: copyOf({ ahead: 3, changes: [], changes_total: 0 }) };
  await press(page, "Commit the merge");
  await expect(p.getByRole("status")).toHaveText("Committed.");
  expect(git.asked.slice(1)).toEqual([
    { action: "resolve", body: { path: NB, take: "theirs" } },
    { action: "commit", body: { message: "Merge main", paths: [] } },
  ]);
});

test("a conflict in a state the console does not know still has to be settled", async ({ page }) => {
  const git = await open(page, copyOf({ merging: true, conflicts: [conflictOf("renamed")] }));
  await openPanel(page, git);
  await expect(panel(page).getByText("Not settled")).toBeVisible();
  await panel(page).getByLabel("Commit message").fill("Merge main");
  await press(page, "Commit the merge");
  await expect(panel(page).getByRole("alert")).toContainText("Settle 1 file first");
  expect(git.asked).toEqual([]);
});

test("a merge is aborted after a confirmation", async ({ page }) => {
  const git = await open(page, copyOf({ merging: true, conflicts: [conflictOf("unsettled")] }));
  await openPanel(page, git);
  await press(page, "Abort merge");
  const dialog = page.getByRole("dialog", { name: "Abort the merge?" });
  await expect(dialog).toBeVisible();
  expect(git.asked).toEqual([]);
  git.ends.abort_merge = { copy: copyOf() };
  await dialog.getByRole("button", { name: "Abort merge" }).click();
  await expect(panel(page).getByRole("status")).toHaveText("Merge aborted.");
  expect(git.asked.map((a) => a.action)).toEqual(["abort-merge"]);
});

test("edits are written before a pull, and the notebook it rewrote is read again", async ({ page }) => {
  const git = await open(page);
  await openPanel(page, git);
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.press("End");
  await page.keyboard.insertText(" this week");
  git.hold = true;
  await press(page, "Pull");
  await expect.poll(() => git.asked.length).toBe(1);
  expect(git.puts).toBe(1);
  git.token = 9;
  git.hold = false;
  await expect(panel(page).getByRole("status")).toHaveText("Pulled.");
  // The remote's text, and the panel still open beside it.
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toHaveText("# Late devices");
});

test("a branch without the notebook is said, and its cells stay", async ({ page }) => {
  const git = await open(page);
  await openPanel(page, git);
  await press(page, "Switch branch");
  await panel(page).getByLabel("Branch name").fill("empty");
  await panel(page).getByRole("checkbox", { name: "Create it from the current commit" }).check();
  git.gone = true;
  git.ends.checkout = { copy: copyOf({ branch: "empty", ahead: undefined, behind: undefined }) };
  await press(page, "Create and switch");
  await expect(panel(page).getByRole("status")).toHaveText("On branch empty.");
  await expect(panel(page).getByText("Not on the remote yet")).toBeVisible();
  await expect(panel(page).getByRole("alert")).toContainText("This notebook is not on this branch.");
  await expect(page.getByRole("textbox", { name: "Cell 2 text" })).toBeVisible();
  expect(git.asked).toEqual([{ action: "checkout", body: { branch: "empty", create: true } }]);
});

test("a failed pull lists its files, and the remote's words are text", async ({ page }) => {
  const git = await open(page, copyOf({ ahead: 1 }));
  await openPanel(page, git);
  const paths = Array.from({ length: 23 }, (_, i) => `data/f${i}.csv`);
  git.ends.pull = { error: { code: "KRISHIV_GIT_LOCAL_CHANGES", message: "x", paths } };
  await press(page, "Pull");
  const alert = panel(page).getByRole("alert");
  await expect(alert).toContainText("These files have changes that would be lost.");
  await expect(alert.getByRole("listitem")).toHaveCount(21);
  await expect(alert.getByRole("listitem").last()).toHaveText("and 3 more files");

  // A helper that was lost kept the files it was writing: that list is cut in the same way.
  const recovered = paths.map((path) => ({ path, recovered_path: `${path}.recovered` }));
  git.ends.pull = { error: { code: "KRISHIV_GIT_OPERATION_LOST", message: "x", recovered } };
  await press(page, "Pull");
  await expect(alert).toContainText("data/f0.csv.recovered");
  await expect(alert.getByRole("listitem")).toHaveCount(21);
  await expect(alert.getByRole("listitem").last()).toHaveText("and 3 more files");

  git.ends.push = { error: { code: "KRISHIV_GIT_REMOTE_REFUSED", message: "<b>protected</b> branch" } };
  await press(page, "Push");
  await expect(alert).toContainText("<b>protected</b> branch");
});

test("discard asks first and sends the chosen files", async ({ page }) => {
  const git = await open(page);
  await openPanel(page, git);
  await panel(page).getByRole("checkbox", { name: "Choose all listed" }).check();
  await press(page, "Discard changes");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("This cannot be undone.");
  git.ends.discard = { copy: copyOf({ changes: [], changes_total: 0 }) };
  await dialog.getByRole("button", { name: "Discard changes" }).click();
  await expect(panel(page).getByRole("status")).toHaveText("Changes discarded.");
  expect(git.asked).toEqual([{ action: "discard", body: { paths: [NB, "lib/clean.py"] } }]);
});

test("the open panel fits every screen size, light and dark", async ({ page }) => {
  const git = await open(page);
  await openPanel(page, git);
  await fitsEverywhere(page, panel(page));
});

test("a merge with both versions open fits every screen size, light and dark", async ({ page }) => {
  const git = await open(page, copyOf({ merging: true, conflicts: [conflictOf("unsettled")] }));
  await openPanel(page, git);
  await press(page, `Open both versions of ${NB}`);
  await expect(panel(page).getByRole("region", { name: "Theirs" })).toBeVisible();
  await fitsEverywhere(page, panel(page));
});
