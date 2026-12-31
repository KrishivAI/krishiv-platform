// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A namespace and nodes for each organization.

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_platform_compute_backend::{
    AnyBackend, BackendError, BackendRef, ComputeBackend, MemberSpec, MemberToken, ObservedState,
};
use krishiv_platform_compute_conformance::{lifecycle, survival};
use krishiv_platform_compute_kubernetes::backend::{KubernetesBackend, KubernetesConfig};
use krishiv_platform_compute_kubernetes::engine_cluster::KrishivCluster;
use krishiv_platform_compute_kubernetes::placement::{NamespacePrefix, Placement};
use uuid::Uuid;

use crate::fake::{Data, Fake, Held, Key, Kill, Probe, Seen, Yield, key, label, object_key};
use crate::{INSTALL, backend, config, spec, trust};

const ORG_A: Uuid = Uuid::from_u128(1);
const ORG_B: Uuid = Uuid::from_u128(1 << 127 | 1);

/// What happens to a member's home: the cluster, its namespace, its object.
type Change<'a> = &'a dyn Fn(&Fake, &str, &Key);

/// A placement by organization.
fn apart() -> Result<Placement, String> {
    let prefix = NamespacePrefix::parse("krishiv-org-").map_err(|e| e.to_string())?;
    Ok(Placement::PerOrganization { prefix })
}

/// A backend by organization over `fake`, where each of `orgs` has its namespace.
fn apart_backend(fake: &Fake, orgs: &[Uuid]) -> Result<KubernetesBackend<Fake, Probe>, String> {
    let placement = apart()?;
    for org in orgs {
        let name = placement.namespace(*org);
        let labels = owned_by(INSTALL.0, *org);
        fake.state().namespaces.insert(name, labels);
    }
    let config = KubernetesConfig {
        placement,
        runtime_class: Some("sandboxed".to_owned()),
        ..config()
    };
    Ok(KubernetesBackend::new(
        config,
        INSTALL,
        fake.clone(),
        Probe(fake.clone()),
    ))
}

fn of(org: Uuid, n: u128) -> MemberSpec {
    MemberSpec {
        org_id: org,
        ..spec(n)
    }
}

#[tokio::test(start_paused = true)]
async fn the_backend_passes_the_conformance_suites_with_a_namespace_per_organization()
-> Result<(), String> {
    let fake = Fake::default();
    let done = lifecycle(
        &AnyBackend::new(apart_backend(&fake, &[ORG_A, ORG_B])?),
        &INSTALL,
        &spec(10),
        &trust(2),
        Duration::from_secs(5),
        &Yield,
        10,
        &Seen(fake.clone()),
    )
    .await;
    assert_eq!(done.map(drop), Ok(()));
    assert!(fake.state().objects.is_empty() && fake.state().secrets.is_empty());
    let (first, second) = (apart_backend(&fake, &[])?, apart_backend(&fake, &[])?);
    let done = survival(
        first,
        || second,
        &INSTALL,
        &spec(10),
        &of(ORG_B, 11),
        Duration::from_secs(5),
        &Yield,
        10,
        &Kill(fake.clone()),
    )
    .await;
    assert_eq!(done, Ok(()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn two_organizations_share_no_namespace_no_node_and_no_secret() -> Result<(), String> {
    let fake = Fake::default();
    let b = apart_backend(&fake, &[ORG_A, ORG_B])?;
    let mut refs = Vec::new();
    for n in 0..20 {
        let org = if n % 3 == 0 { ORG_A } else { ORG_B };
        let r = b.create(&of(org, 100 + n)).await;
        refs.push((org, r.map_err(|e| e.to_string())?));
    }
    let placement = apart()?;
    {
        let state = fake.state();
        assert_eq!(state.objects.len(), 20);
        // Every write, so that a key written to a wrong place first is seen too.
        assert_eq!(state.written.len(), 80);
        let mut homes = BTreeMap::new();
        for ((home, name), object) in &state.objects {
            let org = label(object, "krishiv.ai/org").ok_or("no organization")?;
            let own = placement.namespace(Uuid::parse_str(&org).map_err(|e| e.to_string())?);
            assert_eq!(home, &own);
            homes.insert(name.as_str(), own);
            let pod = &object.spec.pod;
            assert_eq!(
                pod.node_selector,
                Data::from([(
                    "krishiv.node-restriction.kubernetes.io/org".to_owned(),
                    org.clone()
                )])
            );
            assert_eq!(pod.tolerations.len(), 1);
            assert_eq!(pod.tolerations[0].value.as_ref(), Some(&org));
            assert_eq!(pod.runtime_class_name.as_deref(), Some("sandboxed"));
        }
        for (home, name) in &state.written {
            let member = ["-cfg", "-trust", "-tok"]
                .iter()
                .find_map(|kind| name.strip_suffix(kind))
                .unwrap_or(name);
            assert_eq!(homes.get(member), Some(home), "{name}");
        }
    }
    // A reference alone finds the member again, at an address in its organization's namespace.
    let restarted = apart_backend(&fake, &[])?;
    for (org, r) in &refs {
        let seen = restarted.observe(r).await.map_err(|e| e.to_string())?;
        assert_eq!(seen.state, ObservedState::Running);
        let service = format!(".{}.svc:15002", placement.namespace(*org));
        assert!(seen.address.is_some_and(|a| a.ends_with(&service)));
    }
    let listed = restarted.list(&INSTALL).await.map_err(|e| e.to_string())?;
    assert_eq!(listed.len(), 20);
    assert!(listed.iter().all(|(_, r)| refs.iter().any(|(_, k)| k == r)));
    // Without a reference too.
    let member = of(ORG_B, 101).member_id;
    let gone = restarted.delete_member(&member).await;
    assert_eq!(gone, Ok(()));
    assert_eq!(fake.state().objects.len(), 19);
    assert_eq!(fake.state().secrets.len(), 38);
    Ok(())
}

#[tokio::test]
async fn a_namespace_that_is_not_the_organizations_own_gets_no_member() -> Result<(), String> {
    let fake = Fake::default();
    let b = apart_backend(&fake, &[ORG_A])?;
    // Not made yet; made for another organization; made for another install.
    let home = apart()?.namespace(ORG_B);
    for wrong in [
        None,
        Some(Data::new()),
        Some(owned_by(INSTALL.0, ORG_A)),
        Some(owned_by(Uuid::from_u128(8), ORG_B)),
    ] {
        if let Some(labels) = wrong {
            fake.state().namespaces.insert(home.clone(), labels);
        }
        let made = b.create(&of(ORG_B, 10)).await;
        let says = format!("namespace {home} does not ");
        assert!(
            matches!(&made, Err(BackendError::Unavailable { reason }) if reason.contains(&says)),
            "{made:?}"
        );
        assert!(fake.state().objects.is_empty() && fake.state().secrets.is_empty());
    }
    fake.state()
        .namespaces
        .insert(home, owned_by(INSTALL.0, ORG_B));
    assert!(b.create(&of(ORG_B, 10)).await.is_ok());
    Ok(())
}

#[tokio::test]
async fn a_reference_without_a_namespace_is_one_of_the_shared_namespace() -> Result<(), String> {
    let fake = Fake::default();
    let b = backend(&fake);
    b.create(&spec(10)).await.map_err(|e| e.to_string())?;
    let mut old = serde_json::Map::new();
    old.insert("backend".into(), "kubernetes".into());
    old.insert("member".into(), spec(10).member_id.0.to_string().into());
    let old = BackendRef::from_object(old);
    let seen = b.observe(&old).await.map_err(|e| e.to_string())?;
    assert_eq!(seen.state, ObservedState::Running);
    let apart = apart_backend(&fake, &[ORG_A])?;
    let seen = apart.observe(&old).await;
    assert!(
        matches!(seen, Err(BackendError::ForeignRef { .. })),
        "{seen:?}"
    );
    Ok(())
}

/// The labels of `org`'s namespace.
fn owned_by(install: Uuid, org: Uuid) -> Data {
    [("krishiv.ai/install", install), ("krishiv.ai/org", org)]
        .map(|(k, id)| (k.to_owned(), id.to_string()))
        .into()
}

/// How often something was written, and the Secrets.
fn kept(fake: &Fake) -> (usize, BTreeMap<Key, Held>) {
    let state = fake.state();
    (state.written.len(), state.secrets.clone())
}

#[tokio::test]
async fn a_member_that_is_not_in_its_organizations_place_gets_no_new_keys() -> Result<(), String> {
    let nowhere = |fake: &Fake, home: &str, _: &Key| {
        fake.state().namespaces.insert(home.to_owned(), Data::new());
    };
    let given_away = |fake: &Fake, home: &str, _: &Key| {
        let labels = owned_by(INSTALL.0, ORG_B);
        fake.state().namespaces.insert(home.to_owned(), labels);
    };
    let of_another_install = |fake: &Fake, home: &str, _: &Key| {
        let labels = owned_by(Uuid::from_u128(8), ORG_A);
        fake.state().namespaces.insert(home.to_owned(), labels);
    };
    // Restored from a backup under another organization, or without its nodes.
    let relabelled = |fake: &Fake, _: &str, at: &Key| {
        if let Some(o) = fake.state().objects.get_mut(at) {
            let labels = o.metadata.labels.get_or_insert_default();
            labels.insert("krishiv.ai/org".to_owned(), ORG_B.to_string());
        }
    };
    let anywhere = |fake: &Fake, _: &str, at: &Key| {
        if let Some(o) = fake.state().objects.get_mut(at) {
            o.spec.pod.node_selector.clear();
        }
    };
    // Whether the member itself is out of place, or its namespace alone lost its labels.
    let changes: [(Change<'_>, bool); 5] = [
        (&nowhere, false),
        (&given_away, false),
        (&of_another_install, false),
        (&relabelled, true),
        (&anywhere, true),
    ];
    for (n, (change, misplaced)) in changes.into_iter().enumerate() {
        let fake = Fake::default();
        let b = apart_backend(&fake, &[ORG_A])?;
        let r = b.create(&of(ORG_A, 10)).await.map_err(|e| e.to_string())?;
        // As made, both are written.
        assert_eq!(b.update_trust(&r, &trust(2)).await, Ok(()), "{n}");
        let token = MemberToken::new("next".to_owned());
        assert_eq!(b.renew_token(&r, &token).await, Ok(()), "{n}");
        let at = object_key(&r).ok_or("no key")?;
        change(&fake, &at.0, &at);
        let before = kept(&fake);
        assert!(b.update_trust(&r, &trust(3)).await.is_err(), "{n}");
        let token = MemberToken::new("last".to_owned());
        assert!(b.renew_token(&r, &token).await.is_err(), "{n}");
        let after = kept(&fake);
        assert!(before == after, "{n}: a key was written");
        // A member that can run on another organization's nodes gets no queries either.
        let seen = b.observe(&r).await;
        if misplaced {
            let foreign = matches!(seen, Err(BackendError::ForeignRef { .. }));
            assert!(foreign, "{n}: {seen:?}");
        } else {
            let state = seen.map(|o| o.state);
            assert_eq!(state, Ok(ObservedState::Running), "{n}");
        }
        // It can still be stopped, and leaves nothing.
        assert_eq!(b.signal_stop(&r).await, Ok(()), "{n}");
        let ended = b.observe(&r).await.map(|o| o.state);
        assert!(
            matches!(ended, Ok(ObservedState::Exited { .. })),
            "{n}: {ended:?}"
        );
        assert_eq!(b.delete(&r).await, Ok(()), "{n}");
        let state = fake.state();
        assert!(state.objects.is_empty() && state.secrets.is_empty(), "{n}");
    }
    Ok(())
}

#[tokio::test]
async fn a_create_tried_again_takes_only_an_object_in_its_place() -> Result<(), String> {
    let changes: [fn(&mut KrishivCluster); 4] = [
        |o| {
            let labels = o.metadata.labels.get_or_insert_default();
            labels.insert("krishiv.ai/org".to_owned(), ORG_B.to_string());
        },
        |o| o.spec.pod.node_selector.clear(),
        |o| o.spec.pod.tolerations.clear(),
        |o| o.spec.pod.runtime_class_name = None,
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let fake = Fake::default();
        let b = apart_backend(&fake, &[ORG_A])?;
        let asked = of(ORG_A, 10);
        let r = b.create(&asked).await.map_err(|e| e.to_string())?;
        assert_eq!(b.create(&asked).await, Ok(r.clone()), "{n}");
        let at = object_key(&r).ok_or("no key")?;
        fake.state().objects.get_mut(&at).map(change);
        let before = format!("{:?}", fake.state().objects);
        let again = b.create(&asked).await;
        assert!(
            matches!(again, Err(BackendError::Invalid { .. })),
            "{n}: {again:?}"
        );
        // Left alone.
        assert_eq!(format!("{:?}", fake.state().objects), before, "{n}");
    }
    Ok(())
}

#[tokio::test]
async fn a_delete_leaves_what_another_put_under_the_members_names() -> Result<(), String> {
    let fake = Fake::default();
    let b = apart_backend(&fake, &[ORG_A, ORG_B])?;
    let asked = of(ORG_A, 10);
    let r = b.create(&asked).await.map_err(|e| e.to_string())?;
    let (_, name) = object_key(&r).ok_or("no key")?;
    let elsewhere = apart()?.namespace(ORG_B);
    let theirs = Held {
        labels: Data::from([("app".to_owned(), "theirs".to_owned())]),
        data: Data::new(),
    };
    let secret = key(&elsewhere, &format!("{name}-trust"));
    let config = key(&elsewhere, &format!("{name}-cfg"));
    fake.state().secrets.insert(secret.clone(), theirs.clone());
    fake.state().configs.insert(config.clone(), theirs);
    assert_eq!(b.delete_member(&asked.member_id).await, Ok(()));
    let state = fake.state();
    assert!(state.objects.is_empty());
    assert_eq!(state.secrets.keys().collect::<Vec<_>>(), [&secret]);
    assert_eq!(state.configs.keys().collect::<Vec<_>>(), [&config]);
    Ok(())
}

#[tokio::test]
async fn a_namespace_of_another_prefix_does_not_stop_the_sweep() -> Result<(), String> {
    let fake = Fake::default();
    let b = apart_backend(&fake, &[ORG_A, ORG_B])?;
    let asked = of(ORG_B, 10);
    b.create(&asked).await.map_err(|e| e.to_string())?;
    // It kept its labels and lost the rights.
    let old = "before-aaaaaaaaaaaaaaaaaaaaaaaaab".to_owned();
    let labels = owned_by(INSTALL.0, ORG_A);
    fake.state().namespaces.insert(old.clone(), labels);
    fake.state().closed.insert(old);
    let listed = b.list(&INSTALL).await.map(|l| l.len());
    assert_eq!(listed, Ok(1));
    // An organization's own namespace that cannot be read is an error: a part of the list looks like the whole.
    // The member in the other one is removed all the same.
    let closed = apart()?.namespace(ORG_A);
    fake.state().closed.insert(closed.clone());
    assert!(b.list(&INSTALL).await.is_err());
    assert!(b.delete_member(&asked.member_id).await.is_err());
    assert!(fake.state().objects.is_empty() && fake.state().secrets.is_empty());
    // Without the install's label it is another's, or not set up yet.
    let theirs = owned_by(Uuid::from_u128(8), ORG_A);
    for labels in [Data::new(), theirs] {
        fake.state().namespaces.insert(closed.clone(), labels);
        assert_eq!(b.list(&INSTALL).await, Ok(Vec::new()));
        assert_eq!(b.delete_member(&asked.member_id).await, Ok(()));
    }
    Ok(())
}

#[tokio::test]
async fn a_member_is_found_and_removed_in_a_namespace_that_lost_its_labels() -> Result<(), String> {
    for (n, labels) in [
        Data::new(),
        owned_by(INSTALL.0, ORG_B),
        owned_by(Uuid::from_u128(8), ORG_A),
        [("krishiv.ai/install".to_owned(), INSTALL.0.to_string())].into(),
    ]
    .into_iter()
    .enumerate()
    {
        let fake = Fake::default();
        let b = apart_backend(&fake, &[ORG_A])?;
        let asked = of(ORG_A, 10);
        let r = b.create(&asked).await.map_err(|e| e.to_string())?;
        let home = apart()?.namespace(ORG_A);
        fake.state().namespaces.insert(home, labels);
        let listed = b.list(&INSTALL).await;
        assert_eq!(listed, Ok(vec![(asked.member_id, r)]), "{n}");
        assert_eq!(b.delete_member(&asked.member_id).await, Ok(()), "{n}");
        let state = fake.state();
        assert!(
            state.objects.is_empty() && state.secrets.is_empty() && state.configs.is_empty(),
            "{n}"
        );
    }
    Ok(())
}
