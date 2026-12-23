// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether a verified subject token shows a trust rule's claims (ID2-1, the token exchange design section 2): the
//! second half of trying one rule, after [`crate::jose::verify_exchange_token`] verified the token under that
//! rule's own keys.
//!
//! **Every claim of the rule, as an exact string.** The token's claim must be a JSON string equal to the rule's
//! value; a missing claim, or one of another JSON type, is no match (rule 9). GitLab's `ref_protected` and
//! `environment_protected` arrive as strings or booleans, so a boolean is compared as `true` or `false`. The numeric
//! ids (GitHub's `repository_id` and `repository_owner_id`, GitLab's `project_id` and `namespace_id`) may arrive as
//! a JSON integer, compared by its digits; a fraction or an exponent is no match. No other claim has an exception. A Kubernetes rule's `uid` is the service account's, nested at
//! `kubernetes.io.serviceaccount.uid`.
//!
//! **The closed lists, whatever the rule names.** GitHub's `event_name` is one of [`GITHUB_DEFAULT_EVENTS`] when
//! the rule names none (`repository_dispatch` only when named, rule 3). GitLab's `pipeline_source` is one of
//! [`GITLAB_DEFAULT_SOURCES`] when the rule names none (`trigger` and `api` only when named), and never one of
//! [`GITLAB_NEVER_SOURCES`] (rule 4). A token without the claim matches no rule.
//!
//! These parsers follow the providers' documentation; the design asks for captured, expired tokens of the three
//! systems as their tests, and none were at hand for this version.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::trust_rule::{self, TrustProvider};

/// GitHub's `event_name` values a token may have when its rule names none.
pub const GITHUB_DEFAULT_EVENTS: &[&str] = &["push", "workflow_dispatch", "schedule", "release"];

/// GitLab's `pipeline_source` values a token may have when its rule names none.
pub const GITLAB_DEFAULT_SOURCES: &[&str] = &["push", "web", "schedule"];

/// GitLab's `pipeline_source` values no token may have, named or not: a merge request's pipeline and a child
/// pipeline, which may run a fork's code with the parent's protected `ref`.
pub const GITLAB_NEVER_SOURCES: &[&str] = &["merge_request_event", "parent_pipeline"];

/// GitLab's claims that arrive as a string or a boolean.
const GITLAB_BOOLEANS: &[&str] = &["ref_protected", "environment_protected"];

/// The claim that did not match, for the audit record; never its value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the claim {claim} does not match")]
pub struct Mismatch {
    /// The claim's name.
    pub claim: String,
}

fn mismatch(claim: &str) -> Mismatch {
    Mismatch {
        claim: claim.to_owned(),
    }
}

/// Whether `token`'s claims show every claim of a `provider` rule, and its closed lists hold.
///
/// # Errors
/// [`Mismatch`] naming the first claim that does not match.
pub fn matches(
    provider: TrustProvider,
    rule: &BTreeMap<String, String>,
    token: &Map<String, Value>,
) -> Result<(), Mismatch> {
    for (name, want) in rule {
        let got = claim(provider, token, name);
        let same = match got {
            Some(Value::String(got)) => got == want,
            Some(Value::Bool(got))
                if provider == TrustProvider::Gitlab
                    && GITLAB_BOOLEANS.contains(&name.as_str()) =>
            {
                want == if *got { "true" } else { "false" }
            }
            Some(Value::Number(got))
                if trust_rule::id_claims(provider).contains(&name.as_str()) =>
            {
                got.as_u64().is_some_and(|id| id.to_string() == *want)
            }
            _ => false,
        };
        if !same {
            return Err(mismatch(name));
        }
    }
    match provider {
        TrustProvider::Github => closed_list(rule, token, "event_name", GITHUB_DEFAULT_EVENTS, &[]),
        TrustProvider::Gitlab => closed_list(
            rule,
            token,
            "pipeline_source",
            GITLAB_DEFAULT_SOURCES,
            GITLAB_NEVER_SOURCES,
        ),
        TrustProvider::Kubernetes => Ok(()),
    }
}

/// The token's claim `name` as `provider` places it.
fn claim<'a>(
    provider: TrustProvider,
    token: &'a Map<String, Value>,
    name: &str,
) -> Option<&'a Value> {
    match (provider, name) {
        (TrustProvider::Kubernetes, "uid") => token
            .get("kubernetes.io")?
            .get("serviceaccount")?
            .get("uid"),
        _ => token.get(name),
    }
}

/// The token's `name` is a string, not one of `never`, and one of `defaults` unless the rule names it (then the
/// rule's exact value was already matched).
fn closed_list(
    rule: &BTreeMap<String, String>,
    token: &Map<String, Value>,
    name: &str,
    defaults: &[&str],
    never: &[&str],
) -> Result<(), Mismatch> {
    let Some(got) = token.get(name).and_then(Value::as_str) else {
        return Err(mismatch(name));
    };
    if never.contains(&got) || (!rule.contains_key(name) && !defaults.contains(&got)) {
        return Err(mismatch(name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rule(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn map(value: &Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    /// The claims of a GitHub Actions token for a push to `main`, as GitHub's OIDC reference documents them.
    fn github_token() -> Value {
        json!({
            "iss": "https://token.actions.githubusercontent.com",
            "sub": "repo:acme/app:ref:refs/heads/main",
            "repository": "acme/app", "repository_id": "74", "repository_owner": "acme",
            "repository_owner_id": "65", "ref": "refs/heads/main", "ref_type": "branch",
            "event_name": "push",
            "job_workflow_ref": "acme/app/.github/workflows/deploy.yml@refs/heads/main",
        })
    }

    fn github_rule() -> BTreeMap<String, String> {
        rule(&[
            ("repository_id", "74"),
            ("repository_owner_id", "65"),
            ("ref", "refs/heads/main"),
        ])
    }

    /// The claims of a GitLab CI token for a push to a protected `main`, as GitLab's ID token page documents them.
    fn gitlab_token() -> Value {
        json!({
            "iss": "https://gitlab.com", "sub": "project_path:acme/app:ref_type:branch:ref:main",
            "project_id": "22", "project_path": "acme/app", "namespace_id": "4", "namespace_path": "acme",
            "ref": "main", "ref_type": "branch", "ref_protected": "true", "pipeline_source": "push",
        })
    }

    fn gitlab_rule() -> BTreeMap<String, String> {
        rule(&[
            ("project_id", "22"),
            ("namespace_id", "4"),
            ("ref", "main"),
            ("ref_type", "branch"),
            ("ref_protected", "true"),
        ])
    }

    /// The claims of a projected Kubernetes service account token.
    fn kubernetes_token() -> Value {
        json!({
            "iss": "https://kubernetes.default.svc.cluster.local",
            "sub": "system:serviceaccount:ci:deploy",
            "kubernetes.io": {"namespace": "ci",
                              "serviceaccount": {"name": "deploy", "uid": "5c1f-77"}},
        })
    }

    fn kubernetes_rule() -> BTreeMap<String, String> {
        rule(&[
            ("sub", "system:serviceaccount:ci:deploy"),
            ("uid", "5c1f-77"),
        ])
    }

    fn check(
        provider: TrustProvider,
        rule: &BTreeMap<String, String>,
        token: &Value,
    ) -> Result<(), Mismatch> {
        matches(provider, rule, &map(token))
    }

    /// Each claim of the rule missing, different, and of another JSON type; an id as an integer matches.
    fn each_claim_is_exact(
        provider: TrustProvider,
        rule: &BTreeMap<String, String>,
        token: &Value,
    ) {
        assert_eq!(check(provider, rule, token), Ok(()));
        for name in rule.keys() {
            let mut missing = token.clone();
            let mut different = token.clone();
            let mut number = token.clone();
            if provider == TrustProvider::Kubernetes && name == "uid" {
                missing["kubernetes.io"]["serviceaccount"]
                    .as_object_mut()
                    .map(|o| o.remove("uid"));
                different["kubernetes.io"]["serviceaccount"]["uid"] = json!("5c1f-78");
                number["kubernetes.io"]["serviceaccount"]["uid"] = json!(577);
            } else {
                missing.as_object_mut().map(|o| o.remove(name));
                different[name] = json!(format!("{}x", rule[name]));
                number[name] = rule[name].parse::<i64>().map_or(json!(["x"]), |n| json!(n));
            }
            if trust_rule::id_claims(provider).contains(&name.as_str()) {
                assert_eq!(check(provider, rule, &number), Ok(()), "{name} integer");
                let id = rule[name].parse::<u32>().unwrap_or_default();
                number[name] = json!(f64::from(id));
                different[name] = json!(id + 1);
            }
            for (what, token) in [
                ("missing", missing),
                ("different", different),
                ("number", number),
            ] {
                assert_eq!(
                    check(provider, rule, &token),
                    Err(mismatch(name)),
                    "{} {name} {what}",
                    provider.as_str()
                );
            }
        }
    }

    #[test]
    fn every_claim_of_every_provider_is_exact() {
        each_claim_is_exact(TrustProvider::Github, &github_rule(), &github_token());
        each_claim_is_exact(TrustProvider::Gitlab, &gitlab_rule(), &gitlab_token());
        each_claim_is_exact(
            TrustProvider::Kubernetes,
            &kubernetes_rule(),
            &kubernetes_token(),
        );
    }

    #[test]
    fn a_name_reused_under_another_id_does_not_match() {
        let mut token = github_token();
        token["repository_id"] = json!("75");
        assert_eq!(
            check(TrustProvider::Github, &github_rule(), &token),
            Err(mismatch("repository_id"))
        );
        // Kubernetes: the namespace and service account made again get another uid.
        let mut token = kubernetes_token();
        token["kubernetes.io"]["serviceaccount"]["uid"] = json!("9a0e-01");
        assert_eq!(
            check(TrustProvider::Kubernetes, &kubernetes_rule(), &token),
            Err(mismatch("uid"))
        );
        // A top-level `uid` is not the service account's.
        let mut token = kubernetes_token();
        token["kubernetes.io"]["serviceaccount"]
            .as_object_mut()
            .map(|o| o.remove("uid"));
        token["uid"] = json!("5c1f-77");
        assert_eq!(
            check(TrustProvider::Kubernetes, &kubernetes_rule(), &token),
            Err(mismatch("uid"))
        );
    }

    #[test]
    fn github_s_events_are_a_closed_list() {
        for event in GITHUB_DEFAULT_EVENTS {
            let mut token = github_token();
            token["event_name"] = json!(event);
            assert_eq!(
                check(TrustProvider::Github, &github_rule(), &token),
                Ok(()),
                "{event}"
            );
        }
        // Outside the list with a matching `ref`: never, the default branch's `ref` included.
        for event in [
            "pull_request_target",
            "workflow_run",
            "issue_comment",
            "pull_request",
            "repository_dispatch",
        ] {
            let mut token = github_token();
            token["event_name"] = json!(event);
            assert_eq!(
                check(TrustProvider::Github, &github_rule(), &token),
                Err(mismatch("event_name")),
                "{event}"
            );
        }
        let mut token = github_token();
        token.as_object_mut().map(|o| o.remove("event_name"));
        assert_eq!(
            check(TrustProvider::Github, &github_rule(), &token),
            Err(mismatch("event_name"))
        );
        // A rule that names one: that one only.
        let mut named = github_rule();
        named.insert("event_name".to_owned(), "repository_dispatch".to_owned());
        let mut token = github_token();
        token["event_name"] = json!("repository_dispatch");
        assert_eq!(check(TrustProvider::Github, &named, &token), Ok(()));
        assert_eq!(
            check(TrustProvider::Github, &named, &github_token()),
            Err(mismatch("event_name"))
        );
    }

    #[test]
    fn gitlab_s_sources_are_a_closed_list() {
        for source in GITLAB_DEFAULT_SOURCES {
            let mut token = gitlab_token();
            token["pipeline_source"] = json!(source);
            assert_eq!(
                check(TrustProvider::Gitlab, &gitlab_rule(), &token),
                Ok(()),
                "{source}"
            );
        }
        // A merge request pipeline, and a child of one that shows `ref` `main`, protected.
        for source in [
            "merge_request_event",
            "parent_pipeline",
            "trigger",
            "api",
            "chat",
        ] {
            let mut token = gitlab_token();
            token["pipeline_source"] = json!(source);
            assert_eq!(
                check(TrustProvider::Gitlab, &gitlab_rule(), &token),
                Err(mismatch("pipeline_source")),
                "{source}"
            );
        }
        // A rule that names either source of the named-only pair.
        for source in ["trigger", "api"] {
            let mut named = gitlab_rule();
            named.insert("pipeline_source".to_owned(), source.to_owned());
            let mut token = gitlab_token();
            token["pipeline_source"] = json!(source);
            assert_eq!(
                check(TrustProvider::Gitlab, &named, &token),
                Ok(()),
                "{source}"
            );
            assert_eq!(
                check(TrustProvider::Gitlab, &named, &gitlab_token()),
                Err(mismatch("pipeline_source"))
            );
        }
        // Never, even named (a rule cannot be made so, but a stored one is not trusted to say otherwise).
        let mut named = gitlab_rule();
        named.insert("pipeline_source".to_owned(), "parent_pipeline".to_owned());
        let mut token = gitlab_token();
        token["pipeline_source"] = json!("parent_pipeline");
        assert_eq!(
            check(TrustProvider::Gitlab, &named, &token),
            Err(mismatch("pipeline_source"))
        );
    }

    #[test]
    fn gitlab_s_protected_claims_are_strings_or_booleans() {
        let mut token = gitlab_token();
        token["ref_protected"] = json!(true);
        assert_eq!(check(TrustProvider::Gitlab, &gitlab_rule(), &token), Ok(()));
        // An unprotected ref, as a string and as a boolean.
        for unprotected in [json!("false"), json!(false), json!(1), json!("True")] {
            let mut token = gitlab_token();
            token["ref_protected"] = unprotected.clone();
            assert_eq!(
                check(TrustProvider::Gitlab, &gitlab_rule(), &token),
                Err(mismatch("ref_protected")),
                "{unprotected}"
            );
        }
        // A rule on `ref` and `environment` where only one is protected.
        let mut both = gitlab_rule();
        both.insert("environment".to_owned(), "production".to_owned());
        both.insert("environment_protected".to_owned(), "true".to_owned());
        let mut token = gitlab_token();
        token["environment"] = json!("production");
        token["environment_protected"] = json!(false);
        assert_eq!(
            check(TrustProvider::Gitlab, &both, &token),
            Err(mismatch("environment_protected"))
        );
        token["environment_protected"] = json!(true);
        assert_eq!(check(TrustProvider::Gitlab, &both, &token), Ok(()));
        token["ref_protected"] = json!("false");
        assert_eq!(
            check(TrustProvider::Gitlab, &both, &token),
            Err(mismatch("ref_protected"))
        );
        // Booleans count only for GitLab's two claims: GitHub's are strings.
        let mut token = github_token();
        token["ref"] = json!(true);
        let mut odd = github_rule();
        odd.insert("ref".to_owned(), "true".to_owned());
        assert_eq!(
            check(TrustProvider::Github, &odd, &token),
            Err(mismatch("ref"))
        );
    }

    #[test]
    fn a_mismatch_names_the_claim_not_its_value() {
        let mut token = github_token();
        token["ref"] = json!("refs/heads/secret-branch");
        let refused = check(TrustProvider::Github, &github_rule(), &token);
        assert_eq!(refused, Err(mismatch("ref")));
        let text = refused.err().map(|m| m.to_string()).unwrap_or_default();
        assert!(!text.contains("secret") && !text.contains("main"), "{text}");
    }
}
