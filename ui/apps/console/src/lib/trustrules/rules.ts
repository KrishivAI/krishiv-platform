// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A service principal's trust rules: what one is called, the reads, and taking one away.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/rulenames.ts";
import { keys } from "#lib/query.ts";
import { everyPage } from "#lib/tokens/sources.ts";

export type TrustRule = components["schemas"]["TrustRule"];

export const GITLAB = "https://gitlab.com";

export function providerName(provider: string): string {
  if (provider === "github") return m.github();
  if (provider === "gitlab") return m.gitlab();
  if (provider === "kubernetes") return m.kubernetes();
  return provider;
}

/** The address a rule's tokens come from, where the provider's name does not say it: a cluster, or an own GitLab. */
export const ownIssuer = ({ provider, issuer }: Pick<TrustRule, "provider" | "issuer">): string | undefined =>
  provider === "github" || (provider === "gitlab" && issuer === GITLAB) ? undefined : issuer;

/** A rule's title where the issuer stands beside it: the provider and the claim that tells its jobs apart. */
export function ruleTitle({ provider, claims }: Pick<TrustRule, "provider" | "claims">): string {
  const what = claims.sub?.replace(/^system:serviceaccount:/, "") ?? claims.ref ?? claims.environment ?? "";
  return m.ruleName({ provider: providerName(provider), what });
}

/** What a rule is called where one line names it: its title, and the issuer where two rules can differ in nothing else. */
export function ruleName(rule: Pick<TrustRule, "provider" | "claims" | "issuer">): string {
  const issuer = ownIssuer(rule);
  return issuer ? m.ruleNameFrom({ name: ruleTitle(rule), issuer }) : ruleTitle(rule);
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

export async function deleteTrustRule(service_principal: string, rule: string): Promise<void> {
  await api.DELETE("/api/v1/org/service-principals/{service_principal}/trust-rules/{rule}", {
    params: { path: { service_principal, rule } },
  });
}
