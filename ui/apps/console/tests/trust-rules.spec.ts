// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A service principal's trust rules: what each trusts, gives and when it ends; one made per provider with exactly the
// claims typed, the server's warning said and the job's setup shown; a bad field takes the focus and nothing is sent,
// a private key least of all; Delete asks once; a deactivated one gets no new rule.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOW, SERVICE_PRINCIPALS, stubApi, TRUST_RULES, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const CI = SERVICE_PRINCIPALS.items[0]!.id;
const RULES = `/api/v1/org/service-principals/${CI}/trust-rules`;
const NAME = "GitHub Actions, refs/heads/main";

async function open(page: Page, overrides: Overrides = {}, id = CI) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(`/org/service-principals/${id}?tab=trust-rules`);
  await stubs.settled();
  return stubs;
}
const posted = (stubs: Awaited<ReturnType<typeof open>>) =>
  stubs.sent.filter((s) => s.method === "POST" && s.path === RULES).map((s) => s.request.postDataJSON());
const box = (page: Page, name: string | RegExp) => page.getByRole("textbox", { name });

test("each rule shows its claims, what it gives, and whether it ends", async ({ page }) => {
  await open(page);
  const rows = page.getByRole("region", { name: "Trust rules of ci-deploy" }).getByRole("row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1)).toContainText("ref = refs/heads/main");
  await expect(rows.nth(1)).toContainText("15 minutes");
  await expect(rows.nth(2)).toContainText("Pasted keys");
  await expect(rows.nth(2)).toContainText("Never");
  await expect(rows.nth(2)).toContainText("No end");
});

test("a GitHub rule is sent once as typed; the warning and the job's setup follow", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New trust rule" }).click();
  await expect(page.getByRole("combobox", { name: "Where it runs" })).toBeFocused();
  await page.getByRole("button", { name: "Create trust rule" }).click();
  await expect(box(page, "Repository id")).toBeFocused();
  await expect(page.getByText("Give the id: digits only, without a zero in front.")).toHaveCount(2);
  expect(posted(stubs)).toEqual([]);

  await box(page, "Repository id").fill("702913345");
  await box(page, "Owner id").fill("1843201");
  await box(page, "Environment").fill("production");
  await box(page, "Branch or tag").fill("refs/pull/1/merge");
  await page.getByRole("button", { name: "Create trust rule" }).click();
  await expect(page.getByText("Start with refs/heads/ for a branch or refs/tags/ for a tag.")).toBeVisible();
  expect(posted(stubs)).toEqual([]);
  await box(page, "Branch or tag").fill("");
  await page.getByRole("combobox", { name: "The rule ends after" }).selectOption({ label: "No end" });
  await page.getByRole("button", { name: "Create trust rule" }).click();
  await expect(page.getByText("Trust rule created: GitHub Actions, production.")).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("deployment branch rules");
  expect(posted(stubs)).toEqual([
    {
      provider: "github",
      claims: { repository_id: "702913345", repository_owner_id: "1843201", environment: "production" },
      scope: "read",
      token_minutes: 15,
      never_expires: true,
    },
  ]);
  const audience = `${new URL(page.url()).origin}/org/org_01jde6x3rgf8xsrbaebxn7q33a`;
  await expect(box(page, "Audience")).toHaveValue(audience);
  await expect(page.getByRole("region", { name: "Example" })).toContainText(`client_id=${CI}`);
});

test("a GitLab rule says what accepting an unprotected branch or environment allows", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: "New trust rule" }).click();
  await page.getByRole("combobox", { name: "Where it runs" }).selectOption({ label: "GitLab CI" });
  await box(page, "Branch or tag").fill("main");
  await box(page, "Environment").fill("production");
  await expect(page.getByRole("checkbox", { name: "Accept it when it is not protected" })).toHaveAccessibleDescription(
    /Anyone who can push a branch or tag of this name in the project can then sign in/,
  );
  await expect(
    page.getByRole("checkbox", { name: "Accept the environment when it is not protected" }),
  ).toHaveAccessibleDescription(/Anyone who can run a job in this environment can then sign in/);
  await fitsEverywhere(page, page.getByRole("main"));
});

test("a private key is refused on the page and never sent; the public set is", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New trust rule" }).click();
  await page.getByRole("combobox", { name: "Where it runs" }).selectOption({ label: "Kubernetes" });
  await box(page, "Issuer").fill("https://oidc.example.com/id/1");
  await box(page, "Namespace").fill("etl");
  await box(page, "Service account").first().fill("nightly");
  const keys = box(page, /Public keys/);
  await keys.fill('{"keys":[{"kty":"RSA","n":"x","e":"AQAB","d":"secret"}]}');
  await page.getByRole("button", { name: "Create trust rule" }).click();
  await expect(page.getByText("This holds a private key. It was not sent.")).toBeVisible();
  await expect(keys).toBeFocused();
  expect(posted(stubs)).toEqual([]);
  await keys.fill('{"keys":[{"kty":"RSA","n":"x","e":"AQAB"}]}');
  await page.getByRole("button", { name: "Create trust rule" }).click();
  await expect(
    page.getByText("Trust rule created: Kubernetes, etl:nightly, https://oidc.example.com/id/1."),
  ).toBeVisible();
  expect(posted(stubs)).toMatchObject([
    { claims: { sub: "system:serviceaccount:etl:nightly" }, keys: { keys: [{ kty: "RSA", n: "x", e: "AQAB" }] } },
  ]);
});

test("the server's refusal is said and the form keeps what was typed", async ({ page }) => {
  await open(page, {
    [`POST ${RULES}`]: {
      status: 400,
      json: { error: { ...ERROR("KRISHIV_INVALID").error, message: "At most 20 trust rules." } },
    },
  });
  await page.getByRole("button", { name: "New trust rule" }).click();
  await box(page, "Repository id").fill("1");
  await box(page, "Owner id").fill("2");
  await box(page, "Branch or tag").fill("refs/heads/main");
  await page.getByRole("button", { name: "Create trust rule" }).click();
  await expect(page.getByRole("alert")).toContainText("At most 20 trust rules.");
  await expect(box(page, "Repository id")).toHaveValue("1");
});

test("Set up shows a rule's example; Delete asks once, names the rule and closes it", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: `Set up ${NAME}` }).click();
  await expect(page.getByRole("heading", { name: `Set up ${NAME}` })).toBeVisible();
  await page.getByRole("button", { name: `Delete the trust rule ${NAME}` }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("deactivating the service principal stops all of them");
  await fitsEverywhere(page, dialog, { modal: true });
  const path = `${RULES}/${TRUST_RULES.items[0]!.id}`;
  expect(stubs.sent.filter((s) => s.method === "DELETE")).toEqual([]);
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByText(`Trust rule deleted: ${NAME}.`)).toBeVisible();
  await expect(page.getByRole("heading", { name: `Set up ${NAME}` })).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.method === "DELETE").map((s) => s.path)).toEqual([path]);
});

test("a deactivated service principal gets no new rule", async ({ page }) => {
  await open(page, {}, SERVICE_PRINCIPALS.items[1]!.id);
  await expect(page.getByText("so it cannot get a new rule")).toBeVisible();
  await expect(page.getByRole("button", { name: "New trust rule" })).toHaveCount(0);
});

test("the form and the setup pass the accessibility rules", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: `Set up ${NAME}` }).click();
  await expect(box(page, "Audience")).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  await page.getByRole("button", { name: "New trust rule" }).click();
  await page.getByRole("button", { name: "Create trust rule" }).click();
  await expect(box(page, "Repository id")).toBeFocused();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});
