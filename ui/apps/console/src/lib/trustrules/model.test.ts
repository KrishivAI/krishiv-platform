// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { audience, claimLines, type Draft, emptyDraft, example, readKeys, ruleBody } from "./model.ts";
import { ruleName } from "#lib/trustrules/rules.ts";

const NOW = Date.parse("2026-12-01T12:00:00Z");
const github = (over: Partial<Draft> = {}): Draft => ({
  ...emptyDraft(null),
  repositoryId: "702913345",
  ownerId: "1843201",
  ref: "refs/heads/main",
  ...over,
});
const gitlab = (over: Partial<Draft> = {}): Draft => ({
  ...emptyDraft(null, "gitlab"),
  projectId: "12",
  namespaceId: "7",
  ref: "main",
  ...over,
});
const kubernetes = (over: Partial<Draft> = {}): Draft => ({
  ...emptyDraft(null, "kubernetes"),
  issuer: "https://oidc.example.com/id/1",
  namespace: "etl",
  account: "nightly",
  ...over,
});
const sent = (draft: Draft) => {
  const read = ruleBody(draft, NOW);
  if ("problems" in read) throw new Error(JSON.stringify(read.problems));
  return read.body;
};
const refused = (draft: Draft) => {
  const read = ruleBody(draft, NOW);
  return "problems" in read ? Object.keys(read.problems) : [];
};

describe("ruleBody", () => {
  it("sends a GitHub rule by its numbers, with no issuer and no end of its own", () => {
    expect(sent(github({ repositoryId: " 702913345 " }))).toEqual({
      provider: "github",
      claims: { repository_id: "702913345", repository_owner_id: "1843201", ref: "refs/heads/main" },
      scope: "read",
      token_minutes: 15,
    });
  });

  it("sends the optional claims only when given", () => {
    const { claims } = sent(github({ environment: "prod", workflow: "o/r/.github/workflows/d.yml@x", event: "push" }));
    expect(claims).toMatchObject({
      environment: "prod",
      job_workflow_ref: "o/r/.github/workflows/d.yml@x",
      event_name: "push",
    });
  });

  it("refuses names for ids, a rule any branch would meet, and a short ref", () => {
    expect(refused(github({ repositoryId: "etl", ownerId: "" }))).toEqual(["repositoryId", "ownerId"]);
    expect(refused(github({ ref: " " }))).toEqual(["ref"]);
    expect(refused(github({ ref: "main" }))).toEqual(["ref"]);
    expect(refused(github({ ref: "", environment: "prod" }))).toEqual([]);
  });

  it("asks GitLab for unprotected refs only when told to", () => {
    expect(sent(gitlab())).toMatchObject({
      issuer: "https://gitlab.com",
      claims: { project_id: "12", namespace_id: "7", ref: "main", ref_type: "branch" },
    });
    expect(sent(gitlab()).claims).not.toHaveProperty("ref_protected");
    expect(sent(gitlab({ anyRef: true })).claims.ref_protected).toBe("false");
    // The box belongs to an environment that was emptied again.
    expect(sent(gitlab({ anyEnvironment: true })).claims).not.toHaveProperty("environment_protected");
    expect(sent(gitlab({ environment: "prod", anyEnvironment: true })).claims.environment_protected).toBe("false");
  });

  it("names a cluster's workload by its subject", () => {
    expect(sent(kubernetes({ uid: "a-b" })).claims).toEqual({ sub: "system:serviceaccount:etl:nightly", uid: "a-b" });
    expect(refused(kubernetes({ namespace: "etl:x", account: "" }))).toEqual(["namespace", "account"]);
  });

  it.each(["", "http://a.example", "https://u:p@a.example", "https://a.example/?q=1", "https://a.example/#f", "nope"])(
    "refuses the issuer %j",
    (issuer) => expect(refused(kubernetes({ issuer }))).toEqual(["issuer"]),
  );

  it("refuses a value that is too long or holds a control character", () => {
    expect(refused(github({ environment: "a".repeat(501) }))).toEqual(["environment"]);
    expect(refused(github({ environment: "a\tb" }))).toEqual(["environment"]);
  });

  it("sends the workspace and the end that were chosen", () => {
    expect(sent(github({ workspace: "ws_1", life: 30 }))).toMatchObject({
      workspaces: ["ws_1"],
      expires_at: "2026-12-31T12:00:00.000Z",
    });
    const never = sent(github({ life: "never" }));
    expect(never.never_expires).toBe(true);
    expect(never).not.toHaveProperty("expires_at");
  });
});

describe("readKeys", () => {
  const key = { kty: "RSA", kid: "1", n: "x", e: "AQAB" };
  it("passes public keys on as they are", () => {
    expect(readKeys(JSON.stringify({ keys: [key] }))).toEqual({ keys: { keys: [key] } });
  });
  it.each([
    ["not JSON", "{"],
    ["no list", "{}"],
    ["an empty list", '{"keys":[]}'],
    ["a list of text", '{"keys":["a"]}'],
    ["a private key", JSON.stringify({ keys: [key, { ...key, d: "secret" }] })],
    ["a shared key", JSON.stringify({ keys: [{ kty: "oct", k: "secret" }] })],
    ["eleven keys", JSON.stringify({ keys: Array.from({ length: 11 }, () => key) })],
    ["over 16 KiB", JSON.stringify({ keys: [{ ...key, n: "x".repeat(16 * 1024) }] })],
  ])("refuses %s", (_, text) => {
    expect(readKeys(text)).toHaveProperty("problem");
    expect(refused(kubernetes({ keys: text }))).toEqual(["keys"]);
  });
});

describe("a rule on the page", () => {
  const { claims } = sent(github());
  it("shows its claims and is named by the one that tells it apart", () => {
    expect(claimLines({ claims })).toContain("ref = refs/heads/main");
    const issuer = "https://token.actions.githubusercontent.com";
    expect(ruleName({ provider: "github", claims, issuer })).toBe("GitHub Actions, refs/heads/main");
  });

  it("names the issuer where the provider does not say it: the same workload in two clusters", () => {
    const workload = sent(kubernetes()).claims;
    const of = (issuer: string) => ruleName({ provider: "kubernetes", claims: workload, issuer });
    expect(of("https://a.example")).toBe("Kubernetes, etl:nightly, https://a.example");
    expect(of("https://b.example")).not.toBe(of("https://a.example"));
    const lab = (issuer: string) => ruleName({ provider: "gitlab", claims: { ref: "main" }, issuer });
    expect(lab("https://gitlab.com")).not.toContain("gitlab.com");
    expect(lab("https://git.example.com")).toContain("main, https://git.example.com");
  });

  it("ends the script when a call fails or brings no token, instead of going on with an empty one", () => {
    for (const draft of [github(), gitlab(), kubernetes()]) {
      const lines = example(sent(draft), "https://k.example", "aud", "sp_1").split("\n");
      const calls = lines.filter((l) => l.includes("curl"));
      expect(lines.filter((l) => l.endsWith('") || exit 1'))).toHaveLength(calls.length);
      expect(calls.every((l) => l.includes("answer=$("))).toBe(true);
      expect(lines.filter((l) => l.includes("jq -r")).every((l) => l.includes("// empty"))).toBe(true);
      const variable = draft.provider === "github" ? "token" : "KRISHIV_TOKEN";
      expect(lines.map((l) => l.trim())).toContain(`[ -n "$${variable}" ] || exit 1`);
      // A program the job starts must see it.
      const seen =
        draft.provider === "github" ? 'echo "KRISHIV_TOKEN=$token" >> "$GITHUB_ENV"' : "export KRISHIV_TOKEN";
      expect(lines.map((l) => l.trim())).toContain(seen);
    }
  });

  it("gives each provider an example with the audience and the service principal", () => {
    const aud = audience("https://k.example", "org_1");
    expect(aud).toBe("https://k.example/org/org_1");
    const of = (draft: Draft) => example(sent(draft), "https://k.example", aud, "sp_1");
    for (const draft of [github(), gitlab(), kubernetes()]) {
      expect(of(draft)).toContain("https://k.example/api/v1/auth/token");
      expect(of(draft)).toContain("client_id=sp_1");
      expect(of(draft)).toContain(`audience=${aud}`);
    }
    // The audience is one parameter of the address GitHub gives the job.
    expect(of(github())).toContain("&audience=https%3A%2F%2Fk.example%2Forg%2Forg_1");
    expect(of(github())).not.toContain("environment:");
    expect(of(github({ environment: "prod" }))).toContain('environment: "prod"');
    expect(of(kubernetes())).toContain("serviceAccountName: nightly");
  });
});
