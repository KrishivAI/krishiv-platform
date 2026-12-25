// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A service principal's trust rules: which outside job or workload may sign in as it without a stored secret. The
// form's draft and the body it becomes (the server's checks, said beside the field), the reads, and the example that
// shows how the job trades its token.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/trustrules.ts";
import { keys } from "#lib/query.ts";
import { everyPage, type TokenScope } from "#lib/tokens/model.ts";

export type TrustRule = components["schemas"]["TrustRule"];
export type NewTrustRule = components["schemas"]["NewTrustRule"];
export type CreatedTrustRule = components["schemas"]["CreatedTrustRule"];

/** The providers the form offers. */
export const PROVIDERS = ["github", "gitlab", "kubernetes"] as const;
export type Provider = (typeof PROVIDERS)[number];

export function providerName(provider: string): string {
  if (provider === "github") return m.github();
  if (provider === "gitlab") return m.gitlab();
  if (provider === "kubernetes") return m.kubernetes();
  return provider;
}

/** What starts a job. An empty choice sends none: the server then accepts its usual ones, never the last of each
 * list, which another system or person can start. */
export const GITHUB_EVENTS = ["push", "workflow_dispatch", "schedule", "release", "repository_dispatch"] as const;
export const GITLAB_SOURCES = ["push", "web", "schedule", "trigger", "api"] as const;

export const TOKEN_MINUTES = [5, 15, 30, 60] as const;

const GITLAB = "https://gitlab.com";
const DAY = 86_400_000;

/** Days ahead; `null` for the organization's longest; `never` for a rule without an end. */
export type RuleLife = number | null | "never";

export type Draft = {
  provider: Provider;
  repositoryId: string;
  ownerId: string;
  workflow: string;
  event: string;
  issuer: string;
  projectId: string;
  namespaceId: string;
  refType: "branch" | "tag";
  anyRef: boolean;
  anyEnvironment: boolean;
  source: string;
  ref: string;
  environment: string;
  namespace: string;
  account: string;
  uid: string;
  keys: string;
  scope: TokenScope;
  workspace: string;
  minutes: number;
  life: RuleLife;
};

export const emptyDraft = (life: RuleLife, provider: Provider = "github"): Draft => ({
  provider,
  repositoryId: "",
  ownerId: "",
  workflow: "",
  event: "",
  issuer: provider === "gitlab" ? GITLAB : "",
  projectId: "",
  namespaceId: "",
  refType: "branch",
  anyRef: false,
  anyEnvironment: false,
  source: "",
  ref: "",
  environment: "",
  namespace: "",
  account: "",
  uid: "",
  keys: "",
  scope: "read",
  workspace: "",
  minutes: 15,
  life,
});

/** The fields that can be refused, in the form's order: the first bad one takes the focus. */
export const FIELDS = [
  "issuer",
  "repositoryId",
  "ownerId",
  "projectId",
  "namespaceId",
  "ref",
  "environment",
  "workflow",
  "namespace",
  "account",
  "uid",
  "keys",
] as const;
export type Field = (typeof FIELDS)[number];
export type Problems = Partial<Record<Field, string>>;

const CLAIM_MAX = 500;
const KEYS_MAX = 16 * 1024;
/** The members of a private or symmetric JWK. */
const PRIVATE = ["d", "p", "q", "dp", "dq", "qi", "oth", "k"];

function issuerProblem(issuer: string): string | undefined {
  if (issuer === "") return m.issuerRequired();
  let url: URL;
  try {
    url = new URL(issuer);
  } catch {
    return m.issuerBad();
  }
  const plain = url.protocol === "https:" && url.username === "" && url.password === "";
  return plain && !/[?#]/.test(issuer) && issuer.length <= CLAIM_MAX ? undefined : m.issuerBad();
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** The pasted key set, or why it cannot be sent. A private key is refused here, before it leaves the browser. */
export function readKeys(text: string): { keys: Record<string, unknown> } | { problem: string } {
  let set: unknown;
  try {
    set = JSON.parse(text);
  } catch {
    return { problem: m.keysBad() };
  }
  if (!isObject(set) || !Array.isArray(set.keys) || set.keys.length === 0 || !set.keys.every(isObject))
    return { problem: m.keysBad() };
  if (set.keys.some((key: Record<string, unknown>) => PRIVATE.some((member) => member in key)))
    return { problem: m.keysPrivate() };
  if (set.keys.length > 10) return { problem: m.keysTooMany() };
  // As it is sent and as the server counts it: without the spaces and line breaks of the pasted text.
  if (new TextEncoder().encode(JSON.stringify(set)).length > KEYS_MAX) return { problem: m.keysTooLong() };
  return { keys: set };
}

/** The body of the create call, or what is wrong beside each field. */
export function ruleBody(draft: Draft, now: number): { body: NewTrustRule } | { problems: Problems } {
  const problems: Problems = {};
  const claims: Record<string, string> = {};
  const out: NewTrustRule = { provider: draft.provider, claims, scope: draft.scope, token_minutes: draft.minutes };
  const text = (field: Field) => {
    const value = draft[field].trim();
    // eslint-disable-next-line no-control-regex -- the server refuses control characters in a claim
    if (value.length > CLAIM_MAX || /[\u0000-\u001f\u007f]/.test(value)) problems[field] = m.valueBad();
    return value;
  };
  const number = (field: Field, claim: string) => {
    const value = text(field);
    // The exchange compares text, so an id with a zero in front would never match.
    if (!/^[1-9]\d*$/.test(value)) problems[field] = m.numberRequired();
    claims[claim] = value;
  };
  const optional = (field: Field, claim: string) => {
    const value = text(field);
    if (value !== "") claims[claim] = value;
    return value !== "";
  };

  if (draft.provider === "github") {
    number("repositoryId", "repository_id");
    number("ownerId", "repository_owner_id");
    const ref = optional("ref", "ref");
    const environment = optional("environment", "environment");
    if (!ref && !environment) problems.ref = m.refRequired();
    else if (ref && !/^refs\/(heads|tags)\/./.test(claims.ref ?? "")) problems.ref = m.githubRefBad();
    optional("workflow", "job_workflow_ref");
    if (draft.event !== "") claims.event_name = draft.event;
  } else if (draft.provider === "gitlab") {
    out.issuer = text("issuer");
    number("projectId", "project_id");
    number("namespaceId", "namespace_id");
    const ref = optional("ref", "ref");
    const environment = optional("environment", "environment");
    if (!ref && !environment) problems.ref = m.refRequired();
    if (ref) claims.ref_type = draft.refType;
    // The server asks for a protected ref and environment unless the rule says otherwise.
    if (ref && draft.anyRef) claims.ref_protected = "false";
    if (environment && draft.anyEnvironment) claims.environment_protected = "false";
    if (draft.source !== "") claims.pipeline_source = draft.source;
  } else {
    out.issuer = text("issuer");
    const namespace = text("namespace");
    const account = text("account");
    for (const [field, value] of [
      ["namespace", namespace],
      ["account", account],
    ] as const)
      if (!/^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$/.test(value)) problems[field] = m.kubeNameBad();
    claims.sub = `system:serviceaccount:${namespace}:${account}`;
    optional("uid", "uid");
    if (draft.keys.trim() !== "") {
      const read = readKeys(draft.keys);
      if ("problem" in read) problems.keys = read.problem;
      else out.keys = read.keys;
    }
  }
  if (out.issuer !== undefined) {
    const problem = issuerProblem(out.issuer);
    if (problem) problems.issuer = problem;
  }
  if (Object.keys(problems).length > 0) return { problems };

  if (draft.workspace !== "") out.workspaces = [draft.workspace];
  if (draft.life === "never") out.never_expires = true;
  else if (draft.life !== null) out.expires_at = new Date(now + draft.life * DAY).toISOString();
  return { body: out };
}

/** The claims a rule asks for, `name = value`, the way the job's own token spells them. */
export const claimLines = (rule: Pick<TrustRule, "claims">): string[] =>
  Object.entries(rule.claims).map(([name, value]) => `${name} = ${value}`);

/** The address a rule's tokens come from, where the provider's name does not say it: a cluster, or an own GitLab. */
export const ownIssuer = ({ provider, issuer }: Pick<TrustRule, "provider" | "issuer">): string | undefined =>
  provider === "github" || (provider === "gitlab" && issuer === GITLAB) ? undefined : issuer;

/** What a rule is called where one line names it: the provider, the claim that tells its jobs apart, and the issuer
 * where two rules can differ in nothing else. */
export function ruleName(rule: Pick<TrustRule, "provider" | "claims" | "issuer">): string {
  const { provider, claims } = rule;
  const what = claims.sub?.replace(/^system:serviceaccount:/, "") ?? claims.ref ?? claims.environment ?? "";
  const issuer = ownIssuer(rule);
  const name = { provider: providerName(provider), what };
  return issuer ? m.ruleNameFrom({ ...name, issuer }) : m.ruleName(name);
}

/** The audience a job must ask its platform for: the console's address and the organization. */
export const audience = (origin: string, organization: string): string => `${origin}/org/${organization}`;

/** Puts one text member of the answer in `into`, or ends the script: a pipe would hide that `curl` failed, and
 * `jq -r` writes a missing member as the word null. */
const take = (into: string, member: string): string[] => [
  `${into}=$(printf '%s' "$answer" | jq -r '.${member} // empty')`,
  `[ -n "$${into}" ] || exit 1`,
];

/** The call that trades the job's token for one in `into`, for `sh`; `subject` is its `--data-urlencode` argument. */
function exchange(into: string, origin: string, aud: string, servicePrincipal: string, subject: string): string[] {
  return [
    `answer=$(curl -sSf ${origin}/api/v1/auth/token \\`,
    `  -d grant_type=urn:ietf:params:oauth:grant-type:token-exchange \\`,
    `  -d subject_token_type=urn:ietf:params:oauth:token-type:jwt \\`,
    `  -d client_id=${servicePrincipal} \\`,
    `  --data-urlencode "audience=${aud}" \\`,
    `  --data-urlencode "${subject}") || exit 1`,
    ...take(into, "access_token"),
  ];
}

const indent = (lines: string[], by: number) => lines.map((line) => " ".repeat(by) + line);

/** A job's or a workload's setup for one rule, ready to paste. */
export function example(
  rule: Pick<TrustRule, "provider" | "claims">,
  origin: string,
  aud: string,
  servicePrincipal: string,
): string {
  const { environment, sub } = rule.claims;
  if (rule.provider === "github")
    return [
      "jobs:",
      "  krishiv:",
      "    runs-on: ubuntu-latest",
      ...(environment ? [`    environment: ${JSON.stringify(environment)}`] : []),
      "    permissions:",
      "      contents: read",
      "      id-token: write",
      "    steps:",
      "      - run: |",
      ...indent(
        [
          `answer=$(curl -sSf -H "Authorization: Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \\`,
          `  "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=${encodeURIComponent(aud)}") || exit 1`,
          ...take("job_token", "value"),
          ...exchange("token", origin, aud, servicePrincipal, "subject_token=$job_token"),
          'echo "::add-mask::$token"',
          'echo "KRISHIV_TOKEN=$token" >> "$GITHUB_ENV"',
        ],
        10,
      ),
    ].join("\n");
  if (rule.provider === "gitlab")
    return [
      "krishiv:",
      ...(environment ? [`  environment: ${JSON.stringify(environment)}`] : []),
      "  id_tokens:",
      "    JOB_TOKEN:",
      `      aud: ${aud}`,
      "  script:",
      "    - |",
      ...indent(exchange("KRISHIV_TOKEN", origin, aud, servicePrincipal, "subject_token=$JOB_TOKEN"), 6),
      "      export KRISHIV_TOKEN",
    ].join("\n");
  const [namespace = "", account = ""] = (sub ?? "").split(":").slice(2);
  return [
    "apiVersion: v1",
    "kind: Pod",
    "metadata:",
    "  name: krishiv-client",
    `  namespace: ${namespace}`,
    "spec:",
    `  serviceAccountName: ${account}`,
    "  containers:",
    "    - name: main",
    "      image: your-image",
    "      command: [sh, -c]",
    "      args:",
    "        - |",
    ...indent(exchange("KRISHIV_TOKEN", origin, aud, servicePrincipal, "subject_token@/var/run/krishiv/token"), 10),
    "          export KRISHIV_TOKEN",
    "      volumeMounts:",
    "        - name: krishiv-token",
    "          mountPath: /var/run/krishiv",
    "          readOnly: true",
    "  volumes:",
    "    - name: krishiv-token",
    "      projected:",
    "        sources:",
    "          - serviceAccountToken:",
    `              audience: ${aud}`,
    "              expirationSeconds: 600",
    "              path: token",
  ].join("\n");
}

export const trustRulesQuery = (service_principal: string) => ({
  queryKey: keys.trustRules(service_principal),
  queryFn: () =>
    everyPage<TrustRule>(async (query) =>
      body(
        await api.GET("/api/v1/org/service-principals/{service_principal}/trust-rules", {
          params: { path: { service_principal }, query },
        }),
      ),
    ),
});

export const createTrustRule = async (service_principal: string, rule: NewTrustRule): Promise<CreatedTrustRule> =>
  body(
    await api.POST("/api/v1/org/service-principals/{service_principal}/trust-rules", {
      params: { path: { service_principal } },
      body: rule,
    }),
  );

export async function deleteTrustRule(service_principal: string, rule: string): Promise<void> {
  await api.DELETE("/api/v1/org/service-principals/{service_principal}/trust-rules/{rule}", {
    params: { path: { service_principal, rule } },
  });
}
