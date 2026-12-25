// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of the install authority.

//! Tests of the install authority: the chains under the verifier the engine uses (rustls's webpki with aws-lc-rs),
//! the certificates' extensions and the key file.

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krishiv_platform_http::internal::Program;

use rustls::RootCertStore;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier as _;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use x509_cert::Certificate;
use x509_cert::der::Decode as _;
use x509_cert::der::DecodePem as _;
use x509_cert::der::oid::db::rfc5280::{
    ID_CE_BASIC_CONSTRAINTS, ID_CE_EXT_KEY_USAGE, ID_CE_SUBJECT_ALT_NAME, ID_KP_CLIENT_AUTH,
    ID_KP_SERVER_AUTH,
};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, SubjectAltName};

use super::{
    AdminTrust, Authority, AuthorityError, CLIENT_CA_PATH, ISSUER_LIFE, Issued, KEYS_FILE,
    MEMBER_SERVER_LIFE, ManagerCertificate, NOT_YET_VALID, PROGRAM_LIFE, PROGRAM_RENEW_LEFT,
    ProgramCertificate, ROLE_STATEMENTS, StatementsCertificate,
};

type Res = Result<(), Box<dyn std::error::Error>>;

pub(super) const INSTALL: &str = "inst-0f3a";

fn ders(pem: &str) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_default()
}

fn at(time: SystemTime) -> UnixTime {
    UnixTime::since_unix_epoch(time.duration_since(UNIX_EPOCH).unwrap_or_default())
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn roots(pem: &str) -> Result<Arc<RootCertStore>, rustls::Error> {
    let mut store = RootCertStore::empty();
    for der in ders(pem) {
        store.add(der)?;
    }
    Ok(Arc::new(store))
}

/// Whether a member engine anchored at `anchor_pem` (as `krishiv.auth.clientCa`) takes `issued` at `now`.
pub(super) fn member_takes(
    anchor_pem: &str,
    issued: &Issued,
    now: SystemTime,
) -> Result<bool, Box<dyn std::error::Error>> {
    let verifier =
        WebPkiClientVerifier::builder_with_provider(roots(anchor_pem)?, provider()).build()?;
    let chain = ders(&issued.chain_pem);
    let (leaf, rest) = chain.split_first().ok_or("empty chain")?;
    Ok(verifier.verify_client_cert(leaf, rest, at(now)).is_ok())
}

/// Whether `platformd` anchored at the root takes `issued` as the server `name`.
pub(super) fn platformd_takes(
    root_pem: &str,
    issued: &Issued,
    name: &str,
    now: SystemTime,
) -> Result<bool, Box<dyn std::error::Error>> {
    let verifier =
        WebPkiServerVerifier::builder_with_provider(roots(root_pem)?, provider()).build()?;
    let chain = ders(&issued.chain_pem);
    let (leaf, rest) = chain.split_first().ok_or("empty chain")?;
    let name = ServerName::try_from(name.to_owned())?;
    Ok(verifier
        .verify_server_cert(leaf, rest, &name, &[], at(now))
        .is_ok())
}

pub(super) fn leaf(issued: &Issued) -> Result<Certificate, x509_cert::der::Error> {
    let pem = issued
        .chain_pem
        .split_inclusive("-----END CERTIFICATE-----\n")
        .next()
        .unwrap_or_default();
    Certificate::from_pem(pem)
}

pub(super) fn ext(
    cert: &Certificate,
    oid: x509_cert::der::asn1::ObjectIdentifier,
) -> Option<&[u8]> {
    cert.tbs_certificate()
        .extensions()?
        .iter()
        .find(|e| e.extn_id == oid)
        .map(|e| e.extn_value.as_bytes())
}

#[test]
fn the_member_takes_the_program_certificate_and_nothing_else() -> Res {
    let now = SystemTime::now();
    // Made three days ago, so a leaf issued two days ago is inside the issuers' validity.
    let authority = Authority::create(INSTALL, now - Duration::from_secs(3 * 86_400))?;
    let program = authority.issue_program(ROLE_STATEMENTS, now)?;
    assert!(member_takes(authority.program_ca_pem(), &program, now)?);

    // A member's own server leaf (readable by code on the member) chains to the server key: refused.
    let member = authority.issue_member_server(
        "sales-etl",
        &crate::authority::ListenerNames::default(),
        now,
    )?;
    assert!(!member_takes(authority.program_ca_pem(), &member, now)?);
    // Expired: issued two days ago for a day.
    let old = authority.issue_program(ROLE_STATEMENTS, now - Duration::from_secs(2 * 86_400))?;
    assert!(!member_takes(authority.program_ca_pem(), &old, now)?);
    // Another install's program certificate.
    let other = Authority::create("inst-other", now)?;
    let foreign = other.issue_program(ROLE_STATEMENTS, now)?;
    assert!(!member_takes(authority.program_ca_pem(), &foreign, now)?);
    // The program certificate is a client certificate only: not a server one.
    assert!(!platformd_takes(
        authority.root_pem(),
        &program,
        "platformd",
        now
    )?);
    Ok(())
}

#[test]
fn a_member_server_certificate_verifies_for_its_name_only() -> Res {
    let now = SystemTime::now();
    let authority = Authority::create(INSTALL, now)?;
    let member = authority.issue_member_server(
        "sales-etl",
        &crate::authority::ListenerNames::default(),
        now,
    )?;
    assert!(platformd_takes(
        authority.root_pem(),
        &member,
        "sales-etl",
        now
    )?);
    assert!(!platformd_takes(
        authority.root_pem(),
        &member,
        "finance",
        now
    )?);
    let other = Authority::create("inst-other", now)?;
    assert!(!platformd_takes(
        other.root_pem(),
        &member,
        "sales-etl",
        now
    )?);
    Ok(())
}

#[test]
fn the_dataplane_leaf_names_the_data_plane_and_never_platformd() -> Res {
    let now = SystemTime::now();
    let authority = Authority::create(INSTALL, now)?;
    let issued = authority.issue_dataplane("platform-mcp", now)?;
    let cert = leaf(&issued)?;
    assert_eq!(
        cert.tbs_certificate().subject().to_string(),
        format!("CN=krishiv-dataplane,OU=platform-mcp,O={INSTALL}")
    );
    let san = SubjectAltName::from_der(ext(&cert, ID_CE_SUBJECT_ALT_NAME).ok_or("no SAN")?)?;
    let [GeneralName::UniformResourceIdentifier(uri)] = san.0.as_slice() else {
        return Err(format!("SAN {san:?}").into());
    };
    assert_eq!(
        uri.as_str(),
        format!("spiffe://{INSTALL}/krishiv-dataplane/platform-mcp")
    );
    assert_eq!(uri.as_str(), authority.dataplane_uri("platform-mcp"));
    let eku = ExtendedKeyUsage::from_der(ext(&cert, ID_CE_EXT_KEY_USAGE).ok_or("no EKU")?)?;
    assert_eq!(eku.0, [ID_KP_CLIENT_AUTH]);
    let basic = BasicConstraints::from_der(ext(&cert, ID_CE_BASIC_CONSTRAINTS).ok_or("no basic")?)?;
    assert!(!basic.ca);
    let life = issued.not_after.duration_since(now)?;
    assert!(
        life <= PROGRAM_LIFE && life > PROGRAM_LIFE - Duration::from_secs(5),
        "{life:?}"
    );
    assert!(member_takes(authority.program_ca_pem(), &issued, now)?);
    // The same role under the two programs is two principals.
    assert_ne!(
        authority.dataplane_uri(ROLE_STATEMENTS),
        authority.program_uri(Program::Platformd, ROLE_STATEMENTS)
    );
    // A role the engine would not read is never issued.
    let long = "a".repeat(64);
    for role in [
        "",
        "-mcp",
        "platform_mcp",
        "platform.mcp",
        "MCP",
        "a/b",
        "a,b",
        &long,
    ] {
        assert!(authority.issue_dataplane(role, now).is_err(), "{role:?}");
    }
    assert!(authority.issue_dataplane(&long[..63], now).is_ok());
    Ok(())
}

#[test]
fn the_program_leaf_names_the_program_and_carries_no_dns_name() -> Res {
    let now = SystemTime::now();
    let authority = Authority::create(INSTALL, now)?;
    let program = authority.issue_program(ROLE_STATEMENTS, now)?;
    let cert = leaf(&program)?;
    assert_eq!(
        cert.tbs_certificate().subject().to_string(),
        format!("CN=platformd,OU={ROLE_STATEMENTS},O={INSTALL}")
    );
    let san = SubjectAltName::from_der(ext(&cert, ID_CE_SUBJECT_ALT_NAME).ok_or("no SAN")?)?;
    let [GeneralName::UniformResourceIdentifier(uri)] = san.0.as_slice() else {
        return Err(format!("SAN {san:?}").into());
    };
    assert_eq!(
        uri.as_str(),
        format!("spiffe://{INSTALL}/platformd/statements")
    );
    let eku = ExtendedKeyUsage::from_der(ext(&cert, ID_CE_EXT_KEY_USAGE).ok_or("no EKU")?)?;
    assert_eq!(eku.0, [ID_KP_CLIENT_AUTH]);
    let basic = BasicConstraints::from_der(ext(&cert, ID_CE_BASIC_CONSTRAINTS).ok_or("no basic")?)?;
    assert!(!basic.ca);
    let life = program.not_after.duration_since(now)?;
    assert!(
        life <= PROGRAM_LIFE && life > PROGRAM_LIFE - Duration::from_secs(5),
        "{life:?}"
    );
    // The issuing certificates: pathLen 0, one EKU each.
    for (pem, purpose) in [
        (authority.program_ca_pem().to_owned(), ID_KP_CLIENT_AUTH),
        (authority.server.pem.clone(), ID_KP_SERVER_AUTH),
    ] {
        let ca = Certificate::from_pem(pem.as_bytes())?;
        let basic =
            BasicConstraints::from_der(ext(&ca, ID_CE_BASIC_CONSTRAINTS).ok_or("no basic")?)?;
        assert!(basic.ca);
        assert_eq!(basic.path_len_constraint, Some(0));
        assert_eq!(
            ExtendedKeyUsage::from_der(ext(&ca, ID_CE_EXT_KEY_USAGE).ok_or("no EKU")?)?.0,
            [purpose]
        );
    }
    assert!(
        Authority::create(INSTALL, now)?
            .issue_program("a,b", now)
            .is_err()
    );
    assert!(Authority::create("x=y", now).is_err());
    assert!(
        Authority::create("Inst", now).is_err(),
        "upper case refused"
    );
    Ok(())
}

fn settings_of(authority: &Authority, trust: AdminTrust) -> Vec<(String, String)> {
    authority.member_trust(trust).settings
}

fn owned(settings: &[(&str, &str)]) -> Vec<(String, String)> {
    settings
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn the_member_trust_anchors_at_the_program_issuing_certificate() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    for trust in [AdminTrust::Both, AdminTrust::Manager] {
        let given = authority.member_trust(trust).program_ca_pem;
        assert_eq!(given, authority.program_ca_pem());
        assert_ne!(given, authority.root_pem());
    }
    Ok(())
}

#[test]
fn a_member_that_takes_both_gives_admin_to_the_statements_and_the_manager_certificate() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let statements = format!("spiffe://{INSTALL}/platformd/statements");
    let manager = format!("spiffe://{INSTALL}/platformd/manager");
    assert_eq!(
        settings_of(&authority, AdminTrust::Both),
        owned(&[
            ("krishiv.auth.clientCertificates", "required"),
            ("krishiv.auth.clientCa", &format!("file:{CLIENT_CA_PATH}")),
            (
                "krishiv.auth.roles.admin",
                &format!("{statements},{manager}")
            ),
            (
                &format!("krishiv.auth.principals.{statements}.privileges"),
                "impersonate"
            ),
            (
                &format!("krishiv.auth.principals.{statements}.impersonates"),
                "group:krishiv-platform-statements,group:krishiv-platform-writes"
            ),
            (
                "krishiv.auth.impersonation.roles.operator",
                "krishiv-platform-statements"
            ),
            (
                "krishiv.auth.impersonation.roles.admin",
                "krishiv-platform-writes"
            ),
            ("krishiv.flightSql.enabled", "false"),
        ])
    );
    Ok(())
}

#[test]
fn a_member_with_the_impersonation_role_gives_admin_to_the_manager_only() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let statements = format!("spiffe://{INSTALL}/platformd/statements");
    assert_eq!(
        settings_of(&authority, AdminTrust::Manager),
        owned(&[
            ("krishiv.auth.clientCertificates", "required"),
            ("krishiv.auth.clientCa", &format!("file:{CLIENT_CA_PATH}")),
            (
                "krishiv.auth.roles.admin",
                &format!("spiffe://{INSTALL}/platformd/manager")
            ),
            ("krishiv.auth.roles.viewer", &statements),
            (
                &format!("krishiv.auth.principals.{statements}.impersonationRole"),
                "admin"
            ),
            (
                &format!("krishiv.auth.principals.{statements}.impersonationDataOnly"),
                "true"
            ),
            (
                &format!("krishiv.auth.principals.{statements}.privileges"),
                "impersonate"
            ),
            (
                &format!("krishiv.auth.principals.{statements}.impersonates"),
                "group:krishiv-platform-statements,group:krishiv-platform-writes"
            ),
            (
                "krishiv.auth.impersonation.roles.operator",
                "krishiv-platform-statements"
            ),
            (
                "krishiv.auth.impersonation.roles.admin",
                "krishiv-platform-writes"
            ),
            ("krishiv.flightSql.enabled", "false"),
        ])
    );
    Ok(())
}

#[test]
fn the_manager_may_impersonate_nobody() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    for trust in [AdminTrust::Both, AdminTrust::Manager] {
        for (key, value) in settings_of(&authority, trust) {
            assert!(!key.contains("/platformd/manager"), "{trust:?}: {key}");
            assert!(
                !value.contains("/platformd/manager") || key == "krishiv.auth.roles.admin",
                "{trust:?}: {key}={value}"
            );
        }
    }
    Ok(())
}

#[test]
fn the_admin_trust_reads_back_as_written_and_orders_oldest_first() {
    for trust in [AdminTrust::Both, AdminTrust::Manager] {
        assert_eq!(AdminTrust::parse(trust.as_str()), Some(trust));
    }
    assert_eq!(AdminTrust::parse("statements"), None);
    // A member without a recorded trust is older than any with one.
    assert!(None < Some(AdminTrust::Both));
    assert!(AdminTrust::Both < AdminTrust::Manager);
}

#[test]
fn the_two_program_certificates_name_their_roles_and_renew_separately() -> Res {
    let start = SystemTime::now();
    let authority = Arc::new(Authority::create(INSTALL, start)?);
    let statements = StatementsCertificate::new(Arc::clone(&authority), start)?;
    let manager = ManagerCertificate::new(authority, start)?;
    let (first_s, first_m) = (statements.current(start)?, manager.current(start)?);
    assert_ne!(first_s.key_pem, first_m.key_pem);
    let uri = |issued: &Issued| -> Result<String, Box<dyn std::error::Error>> {
        // The leaf comes first in the chain.
        let chain = Certificate::load_pem_chain(issued.chain_pem.as_bytes())?;
        let (_, san) = chain
            .first()
            .ok_or("an empty chain")?
            .tbs_certificate()
            .get_extension::<SubjectAltName>()?
            .ok_or("no SAN")?;
        match san.0.as_slice() {
            [GeneralName::UniformResourceIdentifier(uri)] => Ok(uri.as_str().to_owned()),
            other => Err(format!("{other:?}").into()),
        }
    };
    assert_eq!(
        uri(&first_s)?,
        format!("spiffe://{INSTALL}/platformd/statements")
    );
    assert_eq!(
        uri(&first_m)?,
        format!("spiffe://{INSTALL}/platformd/manager")
    );
    let later = start + PROGRAM_LIFE - PROGRAM_RENEW_LEFT + Duration::from_secs(60);
    assert_ne!(manager.current(later)?.key_pem, first_m.key_pem);
    // The manager's renewal left the statements pair alone; it renews at its own next read.
    assert_eq!(statements.current(start)?.key_pem, first_s.key_pem);
    assert_ne!(statements.current(later)?.key_pem, first_s.key_pem);
    Ok(())
}

/// A fresh directory of this user only (mode `0700`, set explicitly and checked: tempfile's default is
/// `0777 & !umask`; a unique name, made by an exclusive `mkdir`; removed when the guard drops, also when a test
/// returns early) and a path `name` in it that does not exist yet, for the authority's directory.
pub(super) fn scratch(name: &str) -> std::io::Result<(tempfile::TempDir, std::path::PathBuf)> {
    let held = tempfile::Builder::new()
        .prefix("krishiv-authority-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let mode = std::fs::metadata(held.path())?.permissions().mode() & 0o777;
    if mode != 0o700 {
        return Err(std::io::Error::other(format!(
            "scratch directory mode {mode:o}, not 700"
        )));
    }
    let path = held.path().join(name);
    Ok((held, path))
}

#[test]
fn the_key_file_is_owner_only_and_a_second_start_keeps_it() -> Res {
    let (_held_base, base) = scratch("keep")?;
    // The data directory exists; the authority directory under it is made 0700.
    std::fs::create_dir(&base)?;
    let dir = base.join("authority");
    let now = SystemTime::now();
    let (first, made) = Authority::load_or_create(&dir, INSTALL, now)?;
    assert!(made);
    let file = dir.join(KEYS_FILE);
    assert_eq!(
        std::fs::metadata(&file)?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(std::fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        std::fs::read_dir(&dir)?.count(),
        1,
        "no temporary file left"
    );

    let (second, made) = Authority::load_or_create(&dir, INSTALL, now)?;
    assert!(!made);
    assert_eq!(second.root_pem(), first.root_pem());
    assert_eq!(second.program_ca_pem(), first.program_ca_pem());
    // The loaded keys still sign what the first authority's anchors take.
    let program = second.issue_program(ROLE_STATEMENTS, now)?;
    assert!(member_takes(first.program_ca_pem(), &program, now)?);

    // Another install id: refused, file kept.
    assert!(matches!(
        Authority::load_or_create(&dir, "inst-other", now),
        Err(AuthorityError::Corrupt { .. })
    ));
    // Open to the group: refused.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640))?;
    assert!(matches!(
        Authority::load_or_create(&dir, INSTALL, now),
        Err(AuthorityError::Open { .. })
    ));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    // Corrupt: refused, never replaced.
    std::fs::write(&file, b"{\"version\":1}")?;
    let err = Authority::load_or_create(&dir, INSTALL, now)
        .err()
        .ok_or("a corrupt file was taken")?;
    assert!(
        err.to_string().starts_with("install_authority_unreadable"),
        "{err}"
    );
    assert_eq!(std::fs::read(&file)?, b"{\"version\":1}");
    Ok(())
}

#[test]
fn a_directory_open_to_others_is_refused() -> Res {
    let (_held_dir, dir) = scratch("open")?;
    std::fs::create_dir(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
    let got = Authority::load_or_create(&dir, INSTALL, SystemTime::now());
    assert!(matches!(got, Err(AuthorityError::Open { mode: 0o755, .. })));
    Ok(())
}

#[test]
fn a_key_file_that_is_a_fifo_is_refused_without_waiting() -> Res {
    let (_held_dir, dir) = scratch("fifo")?;
    std::fs::create_dir(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    rustix::fs::mknodat(
        rustix::fs::CWD,
        dir.join(KEYS_FILE),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )?;
    let err = Authority::load_or_create(&dir, INSTALL, SystemTime::now())
        .err()
        .ok_or("a FIFO was taken")?;
    assert!(err.to_string().contains("not a regular file"), "{err}");
    Ok(())
}

#[test]
fn a_clock_behind_the_authority_is_refused() -> Res {
    let (_held_base, base) = scratch("clock")?;
    std::fs::create_dir(&base)?;
    let dir = base.join("authority");
    let now = SystemTime::now();
    Authority::load_or_create(&dir, INSTALL, now)?;
    let err = Authority::load_or_create(&dir, INSTALL, now - Duration::from_secs(86_400))
        .err()
        .ok_or("an authority not valid yet was taken")?;
    assert!(matches!(err, AuthorityError::NotYetValid { .. }), "{err}");
    assert!(err.to_string().starts_with(NOT_YET_VALID), "{err}");
    Ok(())
}

#[test]
fn issuers_from_another_authority_are_refused() -> Res {
    let (_held_base, base) = scratch("mixed")?;
    std::fs::create_dir(&base)?;
    let dir = base.join("authority");
    let now = SystemTime::now();
    Authority::load_or_create(&dir, INSTALL, now)?;
    let file = dir.join(KEYS_FILE);
    // The same install id, so only the signature tells the two apart.
    let other = serde_json::to_value(Authority::create(INSTALL, now)?.to_file()?)?;
    let mut kept: serde_json::Value = serde_json::from_slice(&std::fs::read(&file)?)?;
    for field in ["program_key", "program_cert"] {
        kept[field] = other[field].clone();
    }
    std::fs::write(&file, serde_json::to_vec(&kept)?)?;
    let err = Authority::load_or_create(&dir, INSTALL, now)
        .err()
        .ok_or("a mixed authority was taken")?;
    assert!(err.to_string().contains("not signed by this root"), "{err}");
    Ok(())
}

#[test]
fn the_program_certificate_is_renewed_with_twelve_hours_left() -> Res {
    let start = SystemTime::now();
    let authority = Arc::new(Authority::create(INSTALL, start)?);
    let certificate = ProgramCertificate::new(Arc::clone(&authority), ROLE_STATEMENTS, start)?;
    let first = certificate.current(start)?;
    assert_eq!(
        certificate.current(start + Duration::from_secs(11 * 3600))?,
        first
    );
    let later = start + Duration::from_secs(13 * 3600);
    let renewed = certificate.current(later)?;
    assert_ne!(renewed, first);
    assert!(renewed.not_after > first.not_after);
    assert!(member_takes(authority.program_ca_pem(), &renewed, later)?);
    assert!(!format!("{renewed:?}").contains("PRIVATE"));
    Ok(())
}

#[test]
fn an_expired_issuer_is_refused_at_load_and_bounds_its_leaves() -> Res {
    let (_held_base, base) = scratch("expired")?;
    let made_at = SystemTime::now();
    let (made, _) = Authority::load_or_create(&base, INSTALL, made_at)?;
    let end = made.issuers_not_after();
    assert!(end <= made_at + ISSUER_LIFE);
    // A member certificate issued in the issuer's last week ends with the issuer.
    let late = end - Duration::from_secs(7 * 24 * 3600);
    let leaf = made.issue_member_server(
        "member-a",
        &crate::authority::ListenerNames::default(),
        late,
    )?;
    assert!(leaf.not_after <= end);
    assert!(leaf.not_after < late + MEMBER_SERVER_LIFE);
    // Past the issuer: no leaf, and the file no longer loads.
    let after = end + Duration::from_secs(60);
    let refused = made.issue_program(ROLE_STATEMENTS, after);
    assert!(
        matches!(refused, Err(AuthorityError::Expired { .. })),
        "{refused:?}"
    );
    let err = Authority::load_or_create(&base, INSTALL, after)
        .err()
        .ok_or("an expired authority loaded")?;
    assert!(
        err.to_string().starts_with("install_authority_expired"),
        "{err}"
    );
    assert!(base.join(KEYS_FILE).exists(), "never replaced");
    Ok(())
}

#[test]
fn an_expired_program_pair_reports_its_renewal_error() -> Res {
    let start = SystemTime::now();
    let authority = Arc::new(Authority::create(INSTALL, start)?);
    let certificate = ProgramCertificate::new(Arc::clone(&authority), ROLE_STATEMENTS, start)?;
    // Past the issuer, renewal fails: the pair is past its notAfter, so the error is returned.
    let after = authority.issuers_not_after() + Duration::from_secs(60);
    assert!(matches!(
        certificate.current(after),
        Err(AuthorityError::Expired { .. })
    ));
    Ok(())
}

#[test]
fn open_never_makes_an_authority_and_stale_temps_are_removed() -> Res {
    let (_held_base, base) = scratch("open-missing")?;
    let now = SystemTime::now();
    assert!(matches!(
        Authority::open(&base, INSTALL, now),
        Err(AuthorityError::Missing { .. })
    ));
    std::fs::create_dir(&base)?;
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))?;
    let err = Authority::open(&base, INSTALL, now)
        .err()
        .ok_or("opened a missing authority")?;
    assert!(
        err.to_string().starts_with("install_authority_missing"),
        "{err}"
    );
    assert_eq!(std::fs::read_dir(&base)?.count(), 0, "no file made");
    // A crashed start's temp file, ten minutes old, is removed by the next create.
    let stale = base.join(".keys.json.7");
    std::fs::write(&stale, b"x")?;
    let later = now + Duration::from_secs(3600);
    let (made, _) = Authority::load_or_create(&base, INSTALL, later)?;
    assert!(!stale.exists());
    assert_eq!(std::fs::read_dir(&base)?.count(), 1);
    let opened = Authority::open(&base, INSTALL, later)?;
    assert_eq!(opened.root_sha256()?, made.root_sha256()?);
    assert_eq!(made.root_sha256()?.len(), 64);
    assert_ne!(
        Authority::create(INSTALL, later)?.root_sha256()?,
        made.root_sha256()?
    );
    Ok(())
}

/// A rename as a file system without `RENAME_NOREPLACE` answers it (the Linux NFS client: `EINVAL`).
fn no_flag(_: &std::path::Path, _: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(22))
}

#[test]
fn without_the_no_replace_flag_the_file_is_linked_in_place() -> Res {
    let (_held_base, base) = scratch("no-flag")?;
    let now = SystemTime::now();
    let (made, created) = Authority::load_or_create_with(&base, INSTALL, now, &no_flag)?;
    assert!(created);
    let names: Vec<_> = std::fs::read_dir(&base)?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<Result<_, _>>()?;
    assert_eq!(
        names,
        vec![std::ffi::OsString::from(KEYS_FILE)],
        "no temp name left"
    );
    let opened = Authority::open(&base, INSTALL, now)?;
    assert_eq!(opened.root_sha256()?, made.root_sha256()?);
    Ok(())
}

#[test]
fn without_the_no_replace_flag_a_concurrent_start_s_file_is_kept() -> Res {
    let (_held_base, base) = scratch("no-flag-race")?;
    let (_held_theirs_dir, theirs_dir) = scratch("no-flag-theirs")?;
    let now = SystemTime::now();
    let (theirs, _) = Authority::load_or_create(&theirs_dir, INSTALL, now)?;
    let file = base.join(KEYS_FILE);
    let theirs_file = theirs_dir.join(KEYS_FILE);
    // The other start puts its file in place between this one's check and its rename.
    let race = |_: &std::path::Path, _: &std::path::Path| -> std::io::Result<()> {
        std::fs::copy(&theirs_file, &file)?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        no_flag(&file, &file)
    };
    let (kept, created) = Authority::load_or_create_with(&base, INSTALL, now, &race)?;
    assert!(!created);
    assert_eq!(kept.root_sha256()?, theirs.root_sha256()?);
    assert_eq!(std::fs::read(&file)?, std::fs::read(&theirs_file)?);
    assert_eq!(std::fs::read_dir(&base)?.count(), 1, "no temp name left");
    Ok(())
}

#[test]
fn another_rename_error_is_returned_and_the_temp_removed() -> Res {
    let (_held_base, base) = scratch("rename-error")?;
    let denied = |_: &std::path::Path, _: &std::path::Path| -> std::io::Result<()> {
        Err(std::io::Error::from_raw_os_error(13))
    };
    let err = Authority::load_or_create_with(&base, INSTALL, SystemTime::now(), &denied)
        .err()
        .ok_or("made through a refused rename")?;
    assert!(matches!(err, AuthorityError::Io { .. }), "{err:?}");
    assert_eq!(std::fs::read_dir(&base)?.count(), 0);
    Ok(())
}

#[test]
fn a_leaf_cut_to_its_issuer_is_not_renewed_at_every_read() -> Res {
    let start = SystemTime::now();
    let authority = Arc::new(Authority::create(INSTALL, start)?);
    let end = authority.issuers_not_after();
    let late = end - Duration::from_secs(6 * 3600);
    let certificate = ProgramCertificate::new(Arc::clone(&authority), ROLE_STATEMENTS, late)?;
    let first = certificate.current(late)?;
    assert!(first.not_after <= end);
    assert_eq!(
        certificate.current(late + Duration::from_secs(3600))?,
        first
    );
    assert_eq!(certificate.current(end - Duration::from_secs(60))?, first);
    assert!(
        certificate.current(end + Duration::from_secs(1)).is_err(),
        "an ended leaf of an ended issuer is refused, not presented"
    );
    Ok(())
}
