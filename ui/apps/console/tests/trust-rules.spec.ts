// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How GitHub, GitLab or Kubernetes sign in as a service account: what each rule accepts and when it ends; one made
// with exactly the claims typed, refused fields said and nothing sent; a private key never sent; what to put in the job.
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
  await page.goto(`/org/service-principals/${id}`);
  await stubs.settled();
  return stubs;
}
const posted = (stubs: Awaited<ReturnType<typeof open>>) =>
  stubs.sent.filter((s) => s.method === "POST" && s.path === RULES).map((s) => s.request.postDataJSON());
const rows = (page: Page) => page.getByRole("list", { name: "Signs in with" }).getByRole("listitem");
const connect = (page: Page) => page.getByRole("button", { name: "Connect another" }).click();
const send = (page: Page) => page.getByRole("dialog").getByRole("button", { name: "Connect", exact: true }).click();
const more = (page: Page) => page.getByText("More choices", { exact: true }).click();
const box = (page: Page, name: string | RegExp) => page.getByRole("textbox", { name });

test("each connection says when it ends and when it was used; Show the lines says what it accepts", async ({
  page,
}) => {
  await open(page);
  await expect(rows(page).filter({ hasText: NAME })).toContainText("Works until");
  const pasted = rows(page).filter({ hasText: "with pasted keys" });
  await expect(pasted).toContainText("Works until you remove it");
  await expect(pasted).toContainText("never used");
  await page.getByRole("button", { name: `Show the lines for ${NAME}` }).click();
  await expect(page.getByRole("list", { name: "What it accepts" })).toContainText("ref = refs/heads/main");
});

test("a GitHub rule is sent once as typed; the warning and the job's setup follow", async ({ page }) => {
  const stubs = await open(page);
  await connect(page);
  await expect(page.getByRole("combobox", { name: "Connect to" })).toBeFocused();
  await send(page);
  await expect(box(page, "Repository id")).toBeFocused();
  await expect(page.getByText("Give the id: digits only, without a zero in front.")).toHaveCount(2);
  expect(posted(stubs)).toEqual([]);

  await box(page, "Repository id").fill("702913345");
  await box(page, "Owner id").fill("1843201");
  await more(page);
  await box(page, "Environment").fill("production");
  await box(page, "Branch or tag").fill("refs/pull/1/merge");
  await send(page);
  await expect(page.getByText("Start with refs/heads/ for a branch or refs/tags/ for a tag.")).toBeVisible();
  expect(posted(stubs)).toEqual([]);
  await box(page, "Branch or tag").fill("");
  await page.getByRole("combobox", { name: "The rule ends after" }).selectOption({ label: "No end" });
  await send(page);
  await expect(page.getByRole("dialog", { name: "GitHub Actions, production is connected" })).toBeVisible();
  await expect(page.getByRole("dialog").getByRole("status").first()).toContainText("deployment branch rules");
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
  await connect(page);
  await page.getByRole("combobox", { name: "Connect to" }).selectOption({ label: "GitLab CI" });
  await box(page, "Branch or tag").fill("main");
  await more(page);
  await box(page, "Environment").fill("production");
  await expect(page.getByRole("checkbox", { name: "Accept it when it is not protected" })).toHaveAccessibleDescription(
    /Anyone who can push a branch or tag of this name in the project can then sign in/,
  );
  await expect(
    page.getByRole("checkbox", { name: "Accept the environment when it is not protected" }),
  ).toHaveAccessibleDescription(/Anyone who can run a job in this environment can then sign in/);
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
});

test("a private key is refused on the page and never sent; the public set is", async ({ page }) => {
  const stubs = await open(page);
  await connect(page);
  await page.getByRole("combobox", { name: "Connect to" }).selectOption({ label: "Kubernetes" });
  await box(page, "Issuer").fill("https://oidc.example.com/id/1");
  await box(page, "Namespace").fill("etl");
  await box(page, "Service account").first().fill("nightly");
  await more(page);
  const keys = box(page, /Public keys/);
  await keys.fill('{"keys":[{"kty":"RSA","n":"x","e":"AQAB","d":"secret"}]}');
  await send(page);
  await expect(page.getByText("This holds a private key. It was not sent.")).toBeVisible();
  await expect(keys).toBeFocused();
  expect(posted(stubs)).toEqual([]);
  await keys.fill('{"keys":[{"kty":"RSA","n":"x","e":"AQAB"}]}');
  await send(page);
  await expect(
    page.getByRole("dialog", { name: "Kubernetes, etl:nightly, https://oidc.example.com/id/1 is connected" }),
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
  await connect(page);
  await box(page, "Repository id").fill("1");
  await box(page, "Owner id").fill("2");
  await box(page, "Branch or tag").fill("refs/heads/main");
  await send(page);
  await expect(page.getByRole("alert")).toContainText("At most 20 trust rules.");
  await expect(box(page, "Repository id")).toHaveValue("1");
});

test("Remove asks once, names the connection and sends the DELETE", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: `More actions: ${NAME}` }).click();
  await page.getByRole("menuitem", { name: "Remove", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: `Remove ${NAME}?` });
  await fitsEverywhere(page, dialog, { modal: true });
  const deletes = () => stubs.sent.filter((s) => s.method === "DELETE").map((s) => s.path);
  expect(deletes()).toEqual([]);
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect.poll(deletes).toEqual([`${RULES}/${TRUST_RULES.items[0]!.id}`]);
  await expect(dialog).toBeHidden();
});

test("a suspended service account gets no new way in", async ({ page }) => {
  await open(page, {}, SERVICE_PRINCIPALS.items[1]!.id);
  await expect(page.getByText("It cannot sign in and its jobs do not run")).toBeVisible();
  await expect(page.getByRole("button", { name: /^(Connect|Make a token|New token)/ })).toHaveCount(0);
});

test("the page, the form and the setup pass the accessibility rules", async ({ page }) => {
  await open(page);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  await page.getByRole("button", { name: `Show the lines for ${NAME}` }).click();
  await expect(box(page, "Audience")).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  await page.getByRole("button", { name: "Done" }).click();
  await connect(page);
  await send(page);
  await expect(box(page, "Repository id")).toBeFocused();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});
