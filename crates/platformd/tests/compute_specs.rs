// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local` compute loop's spec resolver and readiness probe over the install authority (J6-A2), without a
//! database: a member's spec carries a server certificate whose one name is the member's, the program trust and a
//! token the signer made; the probe, against a TLS fake engine serving that certificate and requiring the program
//! certificate, identifies the member below the floor by the verified name, reports no member for a revision-6
//! engine with an empty id, and leaves unreported another member's name, another install's program certificate and
//! this member's name under another install's root. With the catalogs wired (J6-E4, Postgres), a member declares
//! its own workspace's live catalogs and `samples`, confined to its managed folder.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::Arc;
use std::time::SystemTime;

use jiff::Timestamp;
use krishiv_platform_computes::backend::{
    BackendError, BackendRef, ClientEndpoints, EngineArtifact, MemberId, MemberToken,
};
use krishiv_platform_computes::claims::{ComputeKey, ComputeRow, MemberRow, StartCause};
use krishiv_platform_computes::compute_state::DesiredState;
use krishiv_platform_computes::customer_code::ActAsPath;
use krishiv_platform_computes::local::{self, AdminProbe, Identity, ReadyProbe};
use krishiv_platform_computes::member::MemberState;
use krishiv_platform_computes::pass::{Activity, Specs};
use krishiv_platform_computes::resource_groups;
use krishiv_platform_computes::settings::{Limits, Profile};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_engine_client::fake::{self, Admin};
use krishiv_platform_identity::authority::{Authority, ISSUER_LIFE, LOCK_WAIT, ListenerNames};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{AdminTrust, ComputeId, PlatformId as _, WorkspaceId};
use platformd::compute_internal::METRIC_VIEWS_ROOT;
use platformd::compute_specs::{
    ADMIN_TRUST, COMPUTE_ID_KEY, CatalogWiring, MEMBER_ID_KEY, MemberCredentials, MemberEngine,
    PlatformSpecs, RESULT_CACHE_KEY, admin_tls,
};
use platformd::install_authority::ProgramCertificates;
use platformd::member_storage::MemberStorage;
use serde_json::{Map, Value};
use uuid::Uuid;

const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

type TestResult = Result<(), Box<dyn Error>>;

struct Fixed;

impl MemberCredentials for Fixed {
    fn verification_keys(&self) -> Result<String, BackendError> {
        Ok(r#"{"keys":[]}"#.into())
    }

    fn member_token(
        &self,
        key: &ComputeKey,
        member: MemberId,
    ) -> Result<MemberToken, BackendError> {
        Ok(MemberToken::new(format!(
            "token-{}-{}",
            key.compute_id, member.0
        )))
    }
}

fn certificates() -> Result<ProgramCertificates, Box<dyn Error>> {
    let now = SystemTime::now();
    let authority = Arc::new(Authority::create(&Uuid::new_v4().to_string(), now)?);
    Ok(ProgramCertificates::new(authority, now)?)
}

fn probe_of(certificates: &ProgramCertificates) -> AdminProbe {
    let certificates = certificates.clone();
    AdminProbe::new(Arc::new(move |member| {
        let tls = admin_tls(&certificates, Some(ADMIN_TRUST), member).ok();
        Box::pin(async move { tls })
    }))
}

fn specs(certificates: &ProgramCertificates, member_id: bool) -> PlatformSpecs {
    PlatformSpecs::new(
        MemberEngine {
            artifact: EngineArtifact::Binary("/usr/local/bin/krishiv".into()),
            version: "0.3.1".into(),
            member_id,
            catalogs: false,
            access_check: false,
            statements: false,
            pipelines: false,
            metric_views: false,
        },
        SizeList::open_default(),
        certificates.clone(),
        Arc::new(Fixed),
        ListenerNames::default(),
    )
}

fn compute(backend: &str) -> ComputeRow {
    ComputeRow {
        owner_principal: Uuid::from_u128(9),
        name: "default".into(),
        kind: "interactive".into(),
        profile: Profile::Sql,
        size: "S".into(),
        backend: backend.into(),
        spark_version: "4.1".into(),
        engine_setting: "stable".into(),
        idle_timeout: None,
        desired: DesiredState::Running,
        stop_reason: None,
        deleted: false,
        has_workload: false,
        generation: 1,
    }
}

fn member(id: Uuid, address: Option<String>, admin_port: Option<u16>) -> MemberRow {
    let now = Timestamp::now();
    let backend_ref = admin_port.map(|p| {
        let mut m = Map::new();
        m.insert("admin_port".into(), Value::from(p));
        BackendRef::from_object(m)
    });
    MemberRow {
        id,
        size: "S".into(),
        state: MemberState::Running,
        state_reason: None,
        start_cause: StartCause::Start,
        accepts_new: true,
        address,
        engine_version: None,
        backend_ref,
        act_as_path: krishiv_platform_computes::customer_code::ActAsPath::MemberToken,
        client_endpoints: ClientEndpoints::default(),
        started_at: None,
        ready_at: None,
        last_seen_at: None,
        idle_since: None,
        token_minted_at: None,
        trust_version: None,
        groups_version: None,
        local_uid: None,
        local_uid_freed_at: None,
        local_uid_held_back: false,
        admin_trust: None,
        created_at: now,
        updated_at: now,
    }
}

fn key() -> ComputeKey {
    ComputeKey {
        org_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        compute_id: Uuid::new_v4(),
    }
}

/// The session-open check's settings, all of them with the flag and none without it.
#[tokio::test]
async fn a_member_asks_before_it_opens_a_session_only_with_the_flag() -> TestResult {
    let certificates = certificates()?;
    // Under either admin trust a member records, none (both) and the manager's alone.
    for recorded in [None, Some(AdminTrust::Manager)] {
        let (key, mut row) = (key(), member(Uuid::new_v4(), None, None));
        row.admin_trust = recorded;
        let config = async |access_check: bool| -> Result<Vec<(String, String)>, Box<dyn Error>> {
            let specs = PlatformSpecs::new(
                MemberEngine {
                    artifact: EngineArtifact::Binary("/usr/local/bin/krishiv".into()),
                    version: "0.4.0".into(),
                    member_id: true,
                    catalogs: false,
                    access_check,
                    statements: false,
                    pipelines: false,
                    metric_views: false,
                },
                SizeList::open_default(),
                certificates.clone(),
                Arc::new(Fixed),
                ListenerNames::default(),
            );
            let spec = specs.member_spec(&key, &compute(local::KIND), &row).await?;
            Ok(spec.engine_config)
        };
        let (without, with) = (config(false).await?, config(true).await?);
        assert!(with.is_sorted(), "{recorded:?}: {with:?}");
        let added: Vec<(&str, &str)> = with
            .iter()
            .filter(|setting| !without.contains(setting))
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            added,
            [
                (
                    "krishiv.auth.program.confirmedRoles",
                    "krishiv-dataplane/platform-mcp"
                ),
                ("krishiv.auth.program.trustedRoles", "platformd/statements"),
                ("krishiv.platform.accessCheck.tokenFile", "<member-token>"),
                (
                    "krishiv.platform.accessCheck.url",
                    "<compute-internal-url>/internal/compute/v1/access:check"
                ),
            ],
            "{recorded:?}"
        );
        assert_eq!(
            with.len(),
            without.len() + added.len(),
            "{recorded:?}: nothing else changes"
        );
        // No setting is given twice, and the check's question names the compute.
        for config in [&without, &with] {
            let keys: BTreeSet<&str> = config.iter().map(|(k, _)| k.as_str()).collect();
            assert_eq!(keys.len(), config.len(), "{recorded:?}: {config:?}");
            assert!(keys.contains(COMPUTE_ID_KEY), "{recorded:?}");
            // The recorded trust's settings are all there.
            let trust = recorded.unwrap_or(AdminTrust::Both);
            for setting in certificates.authority().member_trust(trust).settings {
                assert!(config.contains(&setting), "{recorded:?}: {setting:?}");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_image_engine_makes_kubernetes_members_only() -> TestResult {
    let image = format!("registry.example/krishiv@sha256:{}", "a".repeat(64));
    let specs = PlatformSpecs::new(
        MemberEngine {
            artifact: EngineArtifact::Image(image.clone()),
            version: "0.3.1".into(),
            member_id: true,
            catalogs: false,
            access_check: false,
            statements: false,
            pipelines: false,
            metric_views: false,
        },
        SizeList::open_default(),
        certificates()?,
        Arc::new(Fixed),
        ListenerNames::default(),
    );
    let (key, row) = (key(), member(Uuid::new_v4(), None, None));
    let spec = specs
        .member_spec(&key, &compute("kubernetes"), &row)
        .await?;
    assert_eq!(spec.engine, EngineArtifact::Image(image));
    assert!(
        specs
            .member_spec(&key, &compute(local::KIND), &row)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn a_member_named_like_the_program_listener_gets_no_certificate() -> TestResult {
    let id = Uuid::new_v4();
    let name = format!("m-{id}");
    let specs = PlatformSpecs::new(
        MemberEngine {
            artifact: EngineArtifact::Binary("/usr/local/bin/krishiv".into()),
            version: "0.3.1".into(),
            member_id: false,
            catalogs: false,
            access_check: false,
            statements: false,
            pipelines: false,
            metric_views: false,
        },
        SizeList::open_default(),
        certificates()?,
        Arc::new(Fixed),
        ListenerNames::parse(&name)?,
    );
    let row = member(id, None, None);
    let refused = specs.member_spec(&key(), &compute(local::KIND), &row).await;
    assert!(
        matches!(&refused, Err(BackendError::Unavailable { reason }) if reason.contains(&name)),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_member_spec_carries_its_own_certificate_the_program_trust_and_its_token() -> TestResult {
    let certificates = certificates()?;
    let specs = specs(&certificates, false);
    let (key, id) = (key(), Uuid::new_v4());
    let row = member(id, None, None);
    let spec = specs.member_spec(&key, &compute(local::KIND), &row).await?;
    assert_eq!(spec.member_id, MemberId(id));
    assert_eq!(
        spec.engine,
        EngineArtifact::Binary("/usr/local/bin/krishiv".into())
    );
    assert_eq!(spec.size.name, "S");
    assert!(spec.size.cpu_millis >= 1000);
    let keys: Vec<&str> = spec.engine_config.iter().map(|(k, _)| k.as_str()).collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted, "sorted by key");
    assert!(
        keys.contains(&"krishiv.auth.clientCertificates"),
        "{keys:?}"
    );
    assert_eq!(keys.iter().filter(|k| **k == COMPUTE_ID_KEY).count(), 1);
    // The compute's name, which its query events carry: records ingest takes no other.
    let name = format!(
        "{}/{}",
        WorkspaceId::from_uuid(key.workspace_id),
        ComputeId::from_uuid(key.compute_id)
    );
    assert!(
        spec.engine_config
            .contains(&(COMPUTE_ID_KEY.to_owned(), name)),
        "{:?}",
        spec.engine_config
    );
    assert!(
        !keys.contains(&MEMBER_ID_KEY),
        "an engine without CM-E1 refuses the key"
    );
    assert_eq!(
        spec.trust.client_ca_pem,
        certificates.authority().program_ca_pem()
    );
    assert_ne!(
        spec.trust.client_ca_pem,
        certificates.authority().root_pem()
    );
    // The groups of the compute's profile, without its limits: those answer `pending` until the pass sets them.
    assert_eq!(
        spec.resource_groups,
        Some(resource_groups::document(Profile::Sql, &Limits::default()).to_string())
    );
    assert_eq!(
        spec.trust.member_token.expose(),
        format!("token-{}-{id}", key.compute_id)
    );
    // The same certificate until it is due: the trust version is stable and signs nothing new.
    let version = specs
        .trust_version(&key, &compute(local::KIND), &row)
        .await?;
    assert_eq!(version, spec.trust.version());
    assert_eq!(
        specs
            .trust_version(&key, &compute(local::KIND), &row)
            .await?,
        version
    );

    let with_id = self::specs(&certificates, true)
        .member_spec(&key, &compute(local::KIND), &row)
        .await?;
    assert!(
        with_id
            .engine_config
            .contains(&(MEMBER_ID_KEY.to_owned(), id.to_string()))
    );
    // Another backend's compute is not this loop's.
    assert!(matches!(
        specs.member_spec(&key, &compute("registered"), &row).await,
        Err(BackendError::Invalid { .. })
    ));
    let causes = specs.refusal_causes(&key).await?;
    assert_eq!(causes.holding().count(), 0, "{causes:?}");
    Ok(())
}

#[tokio::test]
async fn only_a_sql_computes_members_start_with_the_result_cache_on() -> TestResult {
    let specs = specs(&certificates()?, false);
    let row = member(Uuid::new_v4(), None, None);
    for profile in Profile::ALL {
        let on = if profile == Profile::Sql {
            "true"
        } else {
            "false"
        };
        let compute = ComputeRow {
            profile,
            ..compute(local::KIND)
        };
        let config = specs
            .member_spec(&key(), &compute, &row)
            .await?
            .engine_config;
        let set: Vec<&str> = config
            .iter()
            .filter(|(k, _)| k == RESULT_CACHE_KEY)
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(set, [on], "{profile:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_renewed_authority_changes_a_running_members_trust_version_and_files() -> TestResult {
    let now = SystemTime::now();
    let dir = std::env::temp_dir().join(format!("platformd-specs-{}", Uuid::new_v4()));
    let install = Uuid::new_v4().to_string();
    let (old, _) = Authority::load_or_create(&dir, &install, now - ISSUER_LIFE + 20 * DAY)?;
    let root = old.root_sha256()?;
    let certificates = ProgramCertificates::new(Arc::new(old), now)?;
    let specs = specs(&certificates, false);
    let (key, row) = (key(), member(Uuid::new_v4(), None, None));
    let before = specs
        .member_trust(&key, &compute(local::KIND), &row)
        .await?;
    let version = specs
        .trust_version(&key, &compute(local::KIND), &row)
        .await?;
    assert_eq!(version, before.version());

    let (renewed, did) = Authority::renew(&dir, &install, &root, now, LOCK_WAIT)?;
    std::fs::remove_dir_all(&dir)?;
    assert!(did.is_some());
    let renewed = Arc::new(renewed);
    certificates.statements.adopt(Arc::clone(&renewed), now)?;
    certificates.manager.adopt(renewed, now)?;
    assert_ne!(
        specs
            .trust_version(&key, &compute(local::KIND), &row)
            .await?,
        version,
        "the compute pass sees a difference"
    );
    let after = specs
        .member_trust(&key, &compute(local::KIND), &row)
        .await?;
    assert_eq!(
        after.client_ca_pem,
        certificates.authority().program_ca_pem()
    );
    assert_ne!(after.client_ca_pem, before.client_ca_pem);
    assert_ne!(after.certificate_pem, before.certificate_pem);
    Ok(())
}

#[test]
fn a_member_is_managed_with_the_certificate_its_row_records() -> TestResult {
    let certificates = certificates()?;
    let now = SystemTime::now();
    let statements = certificates.statements.current(now)?.chain_pem;
    let manager = certificates.manager.current(now)?.chain_pem;
    assert_ne!(statements, manager);
    let specs = specs(&certificates, false);
    assert_eq!(
        specs.admin_trust(),
        Some(AdminTrust::Both),
        "a new member's row records what its engine is configured with"
    );
    let id = MemberId(Uuid::new_v4());
    for (trust, expected) in [
        (None, &statements),
        (Some(AdminTrust::Both), &manager),
        (Some(AdminTrust::Manager), &manager),
    ] {
        let tls = specs.member_tls(id, trust)?;
        assert_eq!(&tls.cert_pem, expected, "{trust:?}");
        assert_eq!(tls.domain, local::server_name(id));
        assert_eq!(tls.ca_pem, certificates.authority().root_pem());
    }
    Ok(())
}

#[tokio::test]
async fn a_member_is_configured_with_the_trust_its_row_records() -> TestResult {
    let certificates = certificates()?;
    let specs = specs(&certificates, false);
    // A row without a record is managed with the statements certificate, which only `Both` takes there.
    for (recorded, configured) in [
        (None, AdminTrust::Both),
        (Some(AdminTrust::Both), AdminTrust::Both),
        (Some(AdminTrust::Manager), AdminTrust::Manager),
    ] {
        let mut row = member(Uuid::new_v4(), None, None);
        row.admin_trust = recorded;
        let key = key();
        let spec = specs.member_spec(&key, &compute(local::KIND), &row).await?;
        let mut expected = certificates.authority().member_trust(configured).settings;
        let name = format!(
            "{}/{}",
            WorkspaceId::from_uuid(key.workspace_id),
            ComputeId::from_uuid(key.compute_id)
        );
        expected.push((COMPUTE_ID_KEY.to_owned(), name));
        // A compute with the SQL profile starts its sessions with the result cache on (`computes.md` section 8.1).
        expected.push((RESULT_CACHE_KEY.to_owned(), "true".to_owned()));
        expected.sort();
        assert_eq!(spec.engine_config, expected, "{recorded:?}");
    }
    Ok(())
}

#[tokio::test]
async fn the_probe_identifies_the_member_by_its_verified_name_and_refuses_another() -> TestResult {
    let certificates = certificates()?;
    let specs = specs(&certificates, false);
    let (key, id) = (key(), Uuid::new_v4());
    let spec = specs
        .member_spec(&key, &compute(local::KIND), &member(id, None, None))
        .await?;
    let (fake, admin) = fake::serve_tls(
        &spec.trust.certificate_pem,
        &spec.trust.private_key_pem,
        &spec.trust.client_ca_pem,
    )
    .await?;
    fake.lock().admin = Admin {
        revision: 5,
        member_id: String::new(),
        not_ready: false,
        ..Admin::default()
    };
    let probe = probe_of(&certificates);
    assert_eq!(
        probe.probe(admin, MemberId(id)).await,
        Some(Identity {
            member: Some(MemberId(id))
        }),
        "below the floor: the verified name is the identity"
    );
    assert_eq!(
        probe.probe(admin, MemberId(Uuid::new_v4())).await,
        None,
        "another member's name does not verify: unreported"
    );
    // Another install's program certificate and root: the fake refuses the client, and the probe does not trust
    // the server: unreported.
    let elsewhere = self::certificates()?;
    assert_eq!(
        probe_of(&elsewhere).probe(admin, MemberId(id)).await,
        None,
        "another install's program certificate: unreported"
    );
    // A server certificate with this member's name, issued by another authority: the name alone is not the
    // identity, the install root is.
    let forged = elsewhere.authority().issue_member_server(
        &local::server_name(MemberId(id)),
        &krishiv_platform_identity::authority::ListenerNames::default(),
        SystemTime::now(),
    )?;
    let (_forger, forged_admin) = fake::serve_tls(
        &forged.chain_pem,
        &forged.key_pem,
        &spec.trust.client_ca_pem,
    )
    .await?;
    assert_eq!(
        probe.probe(forged_admin, MemberId(id)).await,
        None,
        "this member's name under another root: unreported"
    );
    // Revision 6 with an empty member id (a CM-E1 engine started without `krishiv.server.memberId`, the flag set
    // `false`): a report of no member, so the start fails as answered wrong.
    fake.lock().admin = Admin {
        revision: 6,
        member_id: String::new(),
        not_ready: false,
        ..Admin::default()
    };
    assert_eq!(
        probe.probe(admin, MemberId(id)).await,
        Some(Identity { member: None })
    );
    // From revision 6 the report is the engine's, not the name.
    let other = Uuid::new_v4();
    fake.lock().admin = Admin {
        revision: 6,
        member_id: other.to_string(),
        not_ready: false,
        ..Admin::default()
    };
    assert_eq!(
        probe.probe(admin, MemberId(id)).await,
        Some(Identity {
            member: Some(MemberId(other))
        })
    );

    // The idle stop's activity over the same TLS: idle, as nothing runs.
    let row = member(
        id,
        Some(format!("127.0.0.1:{}", admin.port() + 1)),
        Some(admin.port()),
    );
    assert!(matches!(
        specs.activity(&key, &compute(local::KIND), &row).await?,
        Activity::Idle { .. }
    ));
    assert!(matches!(
        specs
            .activity(&key, &compute(local::KIND), &member(id, None, Some(1)))
            .await,
        Err(BackendError::Unavailable { .. })
    ));
    Ok(())
}

/// One organization with workspace `Analytics` (catalogs `main`, `Analytics` named for the workspace, `Sales-EU` the
/// engine cannot declare, and `old` in
/// the trash) and workspace `other` (catalog `theirs`); answers the organization and the two workspaces.
async fn catalog_world(db: &TestDb) -> Result<(Uuid, Uuid, Uuid), Box<dyn Error>> {
    let (org, ws, other, owner) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    for (id, name) in [(ws, "Analytics"), (other, "other")] {
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(id.simple().to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, lower($3), $4, 'local')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .bind(id.simple().to_string())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    for (id, catalogs) in [
        (ws, &["main", "Analytics", "Sales-EU", "old"][..]),
        (other, &["theirs"][..]),
    ] {
        let mut tx = db.store.workspace(org, id).await?;
        for name in catalogs {
            sqlx::query(
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by, \
                 deleted_at, purge_after) VALUES ($1, $2, gen_random_uuid(), $3, lower($3), 'managed', $4, $4, \
                 CASE WHEN $3 = 'old' THEN now() END, CASE WHEN $3 = 'old' THEN now() + interval '1 day' END)",
            )
            .bind(org)
            .bind(id)
            .bind(*name)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    }
    Ok((org, ws, other))
}

/// The names a running member is compared with are those a member started now declares: the live catalogs of its own
/// workspace, by engine name, without the one the engine cannot declare.
#[tokio::test]
async fn the_wanted_catalogs_are_those_a_new_member_declares() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws, _other) = catalog_world(&db).await?;
    let key = ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: Uuid::new_v4(),
    };
    let bare = specs(&certificates()?, false);
    assert_eq!(bare.wanted_catalogs(&key).await?, None, "none declared");
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let storage = std::env::temp_dir().join(format!("platformd-specs-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&storage)?;
    let specs = specs(&certificates()?, false).with_catalogs(
        db.store.clone(),
        CatalogWiring {
            iceberg_root: "http://127.0.0.1:7443/internal/compute/v1/iceberg/".to_owned(),
            storage: MemberStorage::Folder(storage.clone()),
            listener_root: "http://127.0.0.1:7443".to_owned(),
        },
    );
    let wanted = specs.wanted_catalogs(&key).await?;
    assert_eq!(
        wanted,
        Some(["analytics", "main", "samples"].map(str::to_owned).to_vec())
    );
    let spec = specs
        .member_spec(
            &key,
            &compute(local::KIND),
            &member(Uuid::new_v4(), None, None),
        )
        .await?;
    assert_eq!(
        Some(krishiv_platform_computes::catalog_settings::declared_in(
            &spec.engine_config
        )),
        wanted
    );
    std::fs::remove_dir_all(&storage)?;
    Ok(())
}

#[tokio::test]
async fn a_member_declares_its_workspaces_live_catalogs_in_its_managed_folder() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws, _other) = catalog_world(&db).await?;
    let root = "http://127.0.0.1:7443/internal/compute/v1/iceberg/";
    // A real storage root: the workspace has no table, so its managed folder does not exist before the spec.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let storage = std::env::temp_dir().join(format!("platformd-specs-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&storage)?;
    let workspace_folder = storage.join(format!("o/{org}/w/{ws}"));
    assert!(!workspace_folder.exists());
    let specs = specs(&certificates()?, false).with_catalogs(
        db.store.clone(),
        CatalogWiring {
            iceberg_root: root.to_owned(),
            storage: MemberStorage::Folder(storage.clone()),
            listener_root: "http://127.0.0.1:7443".to_owned(),
        },
    );
    let key = ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: Uuid::new_v4(),
    };
    let spec = specs
        .member_spec(
            &key,
            &compute(local::KIND),
            &member(Uuid::new_v4(), None, None),
        )
        .await?;
    let config = &spec.engine_config;
    let mut sorted = config.clone();
    sorted.sort();
    assert_eq!(config, &sorted, "sorted by key");
    let get = |k: &str| {
        config
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(
        get("krishiv.io.local.allowedRoots"),
        Some(format!("{}/o/{org}/w/{ws}/", storage.display()).as_str())
    );
    assert_eq!(
        get("krishiv.pipeline.managedStorageRoot"),
        None,
        "an engine that is not said to take it refuses it at start"
    );
    assert!(
        !config.iter().any(|(k, _)| k.contains("metricViewsUrl")),
        "nor the address of the metric views: {config:?}"
    );
    assert!(
        workspace_folder.is_dir(),
        "the engine refuses an allowed root that is not an existing folder: made before the spec names it"
    );
    for catalog in ["main", "samples"] {
        let key = |field: &str| format!("krishiv.catalog.{catalog}.{field}");
        assert_eq!(get(&key("type")), Some("iceberg-rest"), "{catalog}");
        assert_eq!(get(&key("uri")), Some(root), "{catalog}");
        assert_eq!(
            get(&key("warehouse")),
            Some(format!("Analytics/{catalog}").as_str()),
            "{catalog}"
        );
        assert_eq!(get(&key("token")), Some("file:<member-token>"), "{catalog}");
        assert_eq!(get(&key("option.actAsUser")), Some("true"), "{catalog}");
        assert_eq!(get(&key("allowInsecure")), Some("true"), "{catalog}");
    }
    // A catalog named for the workspace: declared under its fold, the warehouse as written.
    assert_eq!(
        get("krishiv.catalog.analytics.warehouse"),
        Some("Analytics/Analytics")
    );
    // Not another workspace's, not one in the trash, not one the engine cannot declare.
    for absent in ["theirs", "old", "sales", "Sales"] {
        assert!(
            !config
                .iter()
                .any(|(k, _)| k.starts_with(&format!("krishiv.catalog.{absent}"))),
            "{absent}: {config:?}"
        );
    }
    // The program trust's settings are still there.
    assert!(
        config.iter().any(|(_, v)| v.contains("<client-ca>")),
        "{config:?}"
    );
    std::fs::remove_dir_all(&storage)?;
    Ok(())
}

#[tokio::test]
async fn a_statement_member_exchanges_the_assertion_at_the_listener_and_reads_no_member_token()
-> TestResult {
    let db = TestDb::new().await?;
    let (org, ws, _other) = catalog_world(&db).await?;
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let storage = std::env::temp_dir().join(format!("platformd-specs-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&storage)?;
    let wiring = CatalogWiring {
        iceberg_root: "http://127.0.0.1:7443/internal/compute/v1/iceberg/".to_owned(),
        storage: MemberStorage::Folder(storage.clone()),
        listener_root: "http://127.0.0.1:7443".to_owned(),
    };
    let engine = |statements| MemberEngine {
        artifact: EngineArtifact::Binary("/usr/local/bin/krishiv".into()),
        version: "0.3.2".into(),
        member_id: true,
        catalogs: true,
        access_check: false,
        statements,
        pipelines: statements,
        metric_views: statements,
    };
    let made = |statements| -> Result<PlatformSpecs, Box<dyn Error>> {
        Ok(PlatformSpecs::new(
            engine(statements),
            SizeList::open_default(),
            certificates()?,
            Arc::new(Fixed),
            ListenerNames::default(),
        ))
    };
    assert_eq!(
        made(true)?.act_as_path(),
        ActAsPath::MemberToken,
        "no catalogs declared: nothing to exchange for"
    );
    assert_eq!(
        made(false)?
            .with_catalogs(db.store.clone(), wiring.clone())
            .act_as_path(),
        ActAsPath::MemberToken
    );
    let specs = made(true)?.with_catalogs(db.store.clone(), wiring);
    assert_eq!(specs.act_as_path(), ActAsPath::Statement);
    let key = ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: Uuid::new_v4(),
    };
    let id = Uuid::new_v4();
    let spec = specs
        .member_spec(
            &key,
            &compute(local::KIND),
            &MemberRow {
                act_as_path: ActAsPath::Statement,
                ..member(id, None, None)
            },
        )
        .await?;
    let get = |k: &str| {
        spec.engine_config
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };
    // The folder that the pipeline routes keep the workspace's own pipelines in.
    assert_eq!(
        get("krishiv.pipeline.managedStorageRoot"),
        Some(format!("file://{}/o/{org}/w/{ws}/_pipelines", storage.display()).as_str())
    );
    // The listener's metric view routes of this workspace, by its id.
    assert_eq!(
        get("krishiv.catalog.main.option.metricViewsUrl"),
        Some(format!("http://127.0.0.1:7443{METRIC_VIEWS_ROOT}/{ws}").as_str())
    );
    let assertion = "krishiv.auth.impersonation.assertion";
    assert_eq!(
        get(&format!("{assertion}.issuer")),
        Some("http://127.0.0.1:7443")
    );
    assert_eq!(
        get(&format!("{assertion}.audience")),
        Some(format!("krishiv:member:{id}").as_str())
    );
    assert_eq!(
        get(&format!("{assertion}.jwksUri")),
        Some("http://127.0.0.1:7443/internal/compute/v1/statement/keys")
    );
    assert_eq!(get("krishiv.catalog.main.auth"), Some("delegated"));
    assert_eq!(
        get("krishiv.catalog.main.tokenEndpoint"),
        Some("http://127.0.0.1:7443/internal/compute/v1/statement/token")
    );
    assert!(
        !spec
            .engine_config
            .iter()
            .any(|(_, v)| v.contains("<member-token>")),
        "{:?}",
        spec.engine_config
    );
    std::fs::remove_dir_all(&storage)?;
    Ok(())
}

/// With the managed tables in an object store: a member is told the store's address and asks for a key per table and
/// statement owner. It is given no key, and a folder only when the install has one beside the store.
#[tokio::test]
async fn a_member_of_an_install_with_an_object_store_gets_its_address_and_no_key() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws, _other) = catalog_world(&db).await?;
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let local = std::env::temp_dir().join(format!("platformd-specs-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&local)?;
    let key = ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: Uuid::new_v4(),
    };
    for folder in [None, Some(local.clone())] {
        let specs = PlatformSpecs::new(
            MemberEngine {
                artifact: EngineArtifact::Binary("/usr/local/bin/krishiv".into()),
                version: "0.4.0".into(),
                member_id: true,
                catalogs: true,
                access_check: false,
                statements: true,
                pipelines: true,
            },
            SizeList::open_default(),
            certificates()?,
            Arc::new(Fixed),
            ListenerNames::default(),
        )
        .with_catalogs(
            db.store.clone(),
            CatalogWiring {
                iceberg_root: "http://127.0.0.1:7443/internal/compute/v1/iceberg/".to_owned(),
                storage: MemberStorage::Bucket {
                    local_folder: folder.clone(),
                    endpoint: "http://minio:9000".to_owned(),
                    region: "us-east-1".to_owned(),
                },
                listener_root: "http://127.0.0.1:7443".to_owned(),
            },
        );
        let row = |act_as_path| MemberRow {
            act_as_path,
            ..member(Uuid::new_v4(), None, None)
        };
        let config = specs
            .member_spec(&key, &compute(local::KIND), &row(ActAsPath::Statement))
            .await?
            .engine_config;
        let get = |k: &str| {
            config
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("krishiv.catalog.main.auth"), Some("delegated"));
        assert!(
            config.iter().any(|(_, v)| v == "http://minio:9000"),
            "{config:?}"
        );
        for secret in [
            "access.key",
            "secret.key",
            "session.token",
            "allowedPrefixes",
        ] {
            assert!(
                !config.iter().any(|(k, _)| k.contains(secret)),
                "{secret}: {config:?}"
            );
        }
        let workspace = folder.map(|f| format!("{}/o/{org}/w/{ws}", f.display()));
        assert_eq!(
            get("krishiv.io.local.allowedRoots").map(str::to_owned),
            workspace.as_ref().map(|w| format!("{w}/"))
        );
        assert_eq!(
            get("krishiv.pipeline.managedStorageRoot").map(str::to_owned),
            workspace.as_ref().map(|w| format!("file://{w}/_pipelines"))
        );
        if let Some(workspace) = workspace {
            assert!(std::path::Path::new(&workspace).is_dir(), "made");
        }
        // A member from before the statement path would share one caller's key with the next.
        let old = specs
            .member_spec(&key, &compute(local::KIND), &row(ActAsPath::MemberToken))
            .await?
            .engine_config;
        assert!(
            !old.iter().any(|(k, _)| k.starts_with("krishiv.catalog.")),
            "{old:?}"
        );
    }
    std::fs::remove_dir_all(&local)?;
    Ok(())
}

/// The error's text goes to the log (`compute_member_failed`), where Postgres's own words must not be.
#[tokio::test]
async fn a_database_error_while_the_catalogs_are_read_is_told_without_its_message() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws, _other) = catalog_world(&db).await?;
    sqlx::query("ALTER TABLE workspaces RENAME COLUMN name TO renamed")
        .execute(&mut db.connect_admin().await?)
        .await?;
    let specs = specs(&certificates()?, false).with_catalogs(
        db.store.clone(),
        CatalogWiring {
            iceberg_root: "http://127.0.0.1:7443/internal/compute/v1/iceberg/".to_owned(),
            // Never reached: the read before it fails.
            storage: MemberStorage::Folder("/krishiv-not-used".into()),
            listener_root: "http://127.0.0.1:7443".to_owned(),
        },
    );
    let key = ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: Uuid::new_v4(),
    };
    let refused = specs
        .member_spec(
            &key,
            &compute(local::KIND),
            &member(Uuid::new_v4(), None, None),
        )
        .await;
    let Err(BackendError::Unavailable { reason }) = refused else {
        return Err(format!("{refused:?}").into());
    };
    assert_eq!(reason, "database: SQLSTATE 42703");
    Ok(())
}

#[tokio::test]
async fn without_the_wiring_a_member_declares_no_catalog() -> TestResult {
    let specs = specs(&certificates()?, false);
    let spec = specs
        .member_spec(
            &key(),
            &compute(local::KIND),
            &member(Uuid::new_v4(), None, None),
        )
        .await?;
    assert!(
        !spec
            .engine_config
            .iter()
            .any(|(k, _)| k.starts_with("krishiv.catalog.") || k == "krishiv.io.local.allowedRoots"),
        "{:?}",
        spec.engine_config
    );
    Ok(())
}

/// Runs `sql` with `binds` in workspace `ws` of `org`.
async fn run(db: &TestDb, org: Uuid, ws: Uuid, sql: &'static str, binds: &[Uuid]) -> TestResult {
    let mut tx = db.store.workspace(org, ws).await?;
    let mut query = sqlx::query(sql);
    for bind in binds {
        query = query.bind(*bind);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// An agent of organization `org` named `name`, owned by `owner`.
async fn agent(
    db: &TestDb,
    org: Uuid,
    ws: Uuid,
    owner: Uuid,
    name: &str,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query("INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'agent', $3, $3)")
        .bind(org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO agents (org_id, id, name_key, owner_id, purpose, created_by) VALUES ($1, $2, $3, $4, 'x', $4)",
    )
    .bind(org)
    .bind(id)
    .bind(name)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn a_members_groups_hold_its_workspaces_agents_with_the_limits_in_force_and_reach_its_engine()
-> TestResult {
    use krishiv_platform_agent::limits::{
        BudgetPeriod, Limits as AgentLimits, capped, with_agents,
    };
    use krishiv_platform_types::{PlatformId as _, ServicePrincipalId};

    let db = TestDb::new().await?;
    let (org, ws, other) = catalog_world(&db).await?;
    let (compute_id, owner) = (Uuid::new_v4(), Uuid::new_v4());
    run(
        &db,
        org,
        ws,
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'owners', 'owners')",
        &[org, owner],
    )
    .await?;
    run(
        &db,
        org,
        ws,
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by, desired_state) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 'running')",
        &[org, ws, compute_id, owner],
    )
    .await?;
    // Bound with its own limits; bound with none (the workspace's defaults); removed, its last token still to end;
    // removed, gone; bound in another workspace only.
    let own = agent(&db, org, ws, owner, "own").await?;
    let defaults = agent(&db, org, ws, owner, "defaults").await?;
    let leaving = agent(&db, org, ws, owner, "leaving").await?;
    let gone = agent(&db, org, ws, owner, "gone").await?;
    let elsewhere = agent(&db, org, ws, owner, "elsewhere").await?;
    for (at, id) in [(ws, own), (ws, defaults), (other, elsewhere)] {
        run(
            &db,
            org,
            at,
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'viewer', $3)",
            &[org, at, id],
        )
        .await?;
    }
    run(
        &db,
        org,
        ws,
        "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, max_concurrent, per_query_memory_bytes, \
         scan_budget_bytes, scan_budget_period, set_by) VALUES ($1, $2, $3, 3, 1073741824, 1000, 'day', $3)",
        &[org, ws, own],
    )
    .await?;
    for (id, sql) in [
        (
            leaving,
            "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, max_result_rows, leaves_at, set_by) \
             VALUES ($1, $2, $3, 10, now() + interval '1 hour', $3)",
        ),
        (
            gone,
            "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, max_result_rows, leaves_at, set_by) \
             VALUES ($1, $2, $3, 10, now() - interval '1 hour', $3)",
        ),
    ] {
        run(&db, org, ws, sql, &[org, ws, id]).await?;
    }
    run(
        &db,
        org,
        ws,
        "INSERT INTO workspace_agent_settings (org_id, workspace_id, max_queued) VALUES ($1, $2, 7)",
        &[org, ws],
    )
    .await?;

    let certificates = certificates()?;
    let specs = specs(&certificates, false).with_groups(db.store.clone());
    let key = ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id,
    };
    let id = Uuid::new_v4();
    let resource_groups::MemberGroups {
        document,
        limits_version,
    } = specs
        .resource_groups(&key, &compute(local::KIND), &member(id, None, None))
        .await?
        .ok_or("a local compute's member holds groups")?;

    let mut tx = db.store.workspace(org, ws).await?;
    let (base, limits) = resource_groups::compute_document(&mut tx, &key, None)
        .await?
        .ok_or("the compute's document")?;
    tx.commit().await?;
    assert_eq!(limits_version, resource_groups::version(&base));
    let cap = limits.memory_per_query_bytes;
    let workspace = AgentLimits {
        max_queued: Some(7),
        ..AgentLimits::default()
    };
    let held = |mine: AgentLimits| {
        let mut held = mine.or(workspace).or(AgentLimits::PLATFORM);
        held.per_query_memory_bytes = capped(held.per_query_memory_bytes, cap).0;
        held
    };
    let mut expected = vec![
        (
            own,
            held(AgentLimits {
                max_concurrent: Some(3),
                per_query_memory_bytes: Some(1 << 30),
                scan_budget_bytes: Some(1000),
                scan_budget_period: Some(BudgetPeriod::Day),
                ..AgentLimits::default()
            }),
        ),
        (defaults, held(AgentLimits::default())),
        (
            leaving,
            held(AgentLimits {
                max_result_rows: Some(10),
                ..AgentLimits::default()
            }),
        ),
    ];
    expected.sort_by_key(|(id, _)| *id);
    let expected: Vec<_> = expected
        .into_iter()
        .map(|(id, limits)| (ServicePrincipalId::from_uuid(id), limits))
        .collect();
    assert_eq!(
        document,
        with_agents(base, resource_groups::ROOT, &expected)?
    );

    // The engine takes the document; a second apply of the same content changes nothing.
    let spec = specs
        .member_spec(&key, &compute(local::KIND), &member(id, None, None))
        .await?;
    let (fake, admin) = fake::serve_tls(
        &spec.trust.certificate_pem,
        &spec.trust.private_key_pem,
        &spec.trust.client_ca_pem,
    )
    .await?;
    fake.lock().admin.groups = Some("{}".into());
    let row = member(
        id,
        Some(format!("127.0.0.1:{}", admin.port() + 1)),
        Some(admin.port()),
    );
    specs
        .apply_groups(&key, &compute(local::KIND), &row, &document)
        .await?;
    let sent = fake.lock().admin.groups.clone().ok_or("held")?;
    assert!(resource_groups::in_force(&sent, &document));
    specs
        .apply_groups(&key, &compute(local::KIND), &row, &document)
        .await?;
    assert_eq!(fake.lock().admin.groups.as_deref(), Some(sent.as_str()));
    assert_eq!(fake.lock().admin.group_writes, 1);
    // Read only: refused, and told.
    fake.lock().admin.groups = None;
    assert!(matches!(
        specs
            .apply_groups(&key, &compute(local::KIND), &row, &document)
            .await,
        Err(BackendError::Unavailable { .. })
    ));

    // A stored period the platform does not know: unavailable, not a document without it.
    run(
        &db,
        org,
        ws,
        "UPDATE agent_workspace_limits SET scan_budget_period = 'week' WHERE org_id = $1 AND workspace_id = $2 \
         AND agent_id = $3",
        &[org, ws, own],
    )
    .await?;
    assert!(matches!(
        specs
            .resource_groups(&key, &compute(local::KIND), &member(id, None, None))
            .await,
        Err(BackendError::Unavailable { .. })
    ));
    // A compute that is no local one, and specs without the store: no groups.
    let gone_key = ComputeKey {
        compute_id: Uuid::new_v4(),
        ..key
    };
    assert_eq!(
        specs
            .resource_groups(&gone_key, &compute(local::KIND), &member(id, None, None))
            .await?,
        None
    );
    assert_eq!(
        self::specs(&certificates, false)
            .resource_groups(&key, &compute(local::KIND), &member(id, None, None))
            .await?,
        None
    );
    Ok(())
}
