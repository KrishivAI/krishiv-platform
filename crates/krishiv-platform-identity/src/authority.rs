// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install authority: the install's own certificate authority, and `platformd`'s program certificate toward a
//! compute's engine (CS13's platform principal; HQ1-2 (a)).
//!
//! Three P-256 keys: the **root** (self-signed, `pathLen` 1), the **program issuing key** (under the root,
//! `pathLen` 0, EKU `clientAuth` only) and the **server-certificate key** (under the root, `pathLen` 0, EKU
//! `serverAuth` only). A member's engine trusts only the program issuing certificate for its clients
//! ([`MemberTrust`]): a member's own server leaf, which code running on the member can read, chains to the server
//! key and is refused as a client. `platformd`'s leaf ([`ProgramCertificate`]) names the program, its role and the
//! install (`CN=platformd, OU=<role>, O=<install>`, URI SAN `spiffe://<install>/platformd/<role>`, no DNS name),
//! lives 24 hours and is renewed at 12; its key is made per issue and never written down. The data plane has a leaf
//! of its own under the same key ([`Authority::issue_dataplane`], `spiffe://<install>/krishiv-dataplane/<role>`), so
//! an engine never takes one program for the other.
//!
//! `platformd` has two such certificates. The **statements** one ([`StatementsCertificate`]) runs statements for users
//! and is the only one that may act for somebody; the **manager** one ([`ManagerCertificate`]) manages members on
//! their admin service and acts for nobody. What a member grants each is its [`AdminTrust`], fixed when it starts.
//!
//! On a member's engine the statements URI may impersonate two groups, each the one impersonation group of its role:
//!
//! | Group | Engine role | For |
//! |---|---|---|
//! | [`STATEMENTS_GROUP`] | [`STATEMENTS_ROLE`] | a statement that only reads; the role cannot write |
//! | [`WRITES_GROUP`] | [`ENGINE_ROLE`] | a statement that may write |
//!
//! The engine caps an end user's role at the caller's, and lets only `admin` write. So under [`AdminTrust::Both`] the
//! statements URI has [`ENGINE_ROLE`] itself, beside the manager; under [`AdminTrust::Manager`] the engine takes the
//! cap from a setting of its own and the statements URI is only a [`SESSION_ROLE`]. `admin` also may run client code
//! and write outside the workspace's catalogs, so [`WRITES_GROUP`] is only for a session the engine confirms to
//! refuse those, never for a plain one. A member started before the group existed does not know it and refuses the
//! call.
//!
//! The issuing certificates live [`ISSUER_LIFE`]; [`Authority::renew`] signs them again from the root, same keys,
//! before they end (module `renew`). [`Authority::open`] refuses a file whose root or issuing certificate is past
//! its `notAfter` ([`EXPIRED`]), and no leaf outlives the certificate that issued it.
//!
//! The three private keys and their certificates are one file, [`KEYS_FILE`] under the directory `platformd` is given (directory `0700`, file `0600`,
//! created without replacing: a second start keeps the first authority). A file that does not read stops the caller with [`AuthorityError`]: a new
//! authority made silently would end every member's trust. Created under a fresh name and renamed into place without replacing
//! (`renameat2(RENAME_NOREPLACE)`), then the directory is synced. When the install's root key exists the file is wrapped under it with label
//! `krishiv.installauthority.v1`, a version step (read N, write N+1).

use krishiv_platform_http::internal::Program;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::time::{Duration, SystemTime};
use zeroize::Zeroizing;

use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _, LineEnding};
use serde::{Deserialize, Serialize};
use x509_cert::builder::profile::BuilderProfile;
use x509_cert::builder::{Builder as _, CertificateBuilder};
use x509_cert::der::asn1::{Ia5String, ObjectIdentifier};
use x509_cert::der::oid::db::rfc5280::{ID_KP_CLIENT_AUTH, ID_KP_SERVER_AUTH};
use x509_cert::der::{DecodePem as _, EncodePem as _};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages,
    SubjectAltName, SubjectKeyIdentifier,
};
use x509_cert::ext::{Extension, ToExtension as _};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::{SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
use x509_cert::time::{Time, Validity};
use x509_cert::{Certificate, TbsCertificate};

mod program;
mod programs;
mod renew;
pub use program::{ManagerCertificate, ProgramCertificate, StatementsCertificate};
pub use programs::{
    LISTENER_NAMES_INVALID, ListenerNames, ListenerNamesError, MEMBER_NAME_REFUSED,
    PROGRAM_NOT_ISSUABLE, PROGRAMS_SERVER_ROLE, ProgramLeaf, certificate_not_after,
};
pub(crate) use renew::DirLock;
pub use renew::{ISSUER_RENEW_LEFT, LOCK_FILE, LOCK_WAIT, RENEW_ACTION};

/// The file holding the authority, under the directory the caller names.
pub const KEYS_FILE: &str = "keys.json";
/// The file's format version; a reader refuses any other.
pub const KEYS_VERSION: u32 = 1;
/// The reason word a start that cannot read the authority stops with.
pub const UNREADABLE: &str = "install_authority_unreadable";
/// The reason word when the directory holds no authority file and the caller asked for one that exists.
pub const MISSING: &str = "install_authority_missing";
/// The reason word when the root or an issuing certificate, or the certificate a leaf would come from, has expired.
pub const EXPIRED: &str = "install_authority_expired";
/// The reason word when the root or an issuing certificate is not valid yet: this machine's clock is behind the one
/// the authority was made with.
pub const NOT_YET_VALID: &str = "install_authority_not_yet_valid";
/// The reason word when a name, a key or a certificate cannot be built.
pub const BUILD: &str = "install_authority_build";
/// The engine role the manager's URI has on a member (`krishiv.auth.roles.<role>`), and the role whose one
/// impersonation group is [`WRITES_GROUP`]: only `admin` writes. Which other URI has it is [`AdminTrust`]'s.
pub const ENGINE_ROLE: &str = "admin";
/// The engine role whose one impersonation group is [`STATEMENTS_GROUP`]: it reads, and cannot write.
pub const STATEMENTS_ROLE: &str = "operator";
/// The audit action of the authority's creation (an install record, no organization).
pub const CREATE_ACTION: &str = "install_authority.create";
/// The engine role the statements URI has under [`AdminTrust::Manager`]: the least one that may open a session.
pub const SESSION_ROLE: &str = "viewer";
/// The engine setting that turns Flight SQL on or off.
const FLIGHT_SQL_KEY: &str = "krishiv.flightSql.enabled";
/// The role of the program certificate the statement routes present (`/api/v1` statements and the MCP route).
pub const ROLE_STATEMENTS: &str = "statements";
/// The data plane's program name, in its certificates' subject and SPIFFE id.
const DATAPLANE: &str = "krishiv-dataplane";
/// The role of the program certificate the sandbox manager presents to the agents of sandboxes.
pub const ROLE_SANDBOX_CONTROL: &str = "sandbox-control";
/// The role of the program certificate for a member's admin service: activity, probe, resource groups, sessions.
pub const ROLE_MANAGER: &str = "manager";
/// The group the platform principal impersonates on a member's engine (CS13 (2)).
pub const STATEMENTS_GROUP: &str = "krishiv-platform-statements";
/// The group of a statement that may write (see the module docs for the sessions it is for).
pub const WRITES_GROUP: &str = "krishiv-platform-writes";
/// How long the root lives.
pub const ROOT_LIFE: Duration = Duration::from_secs(20 * 365 * 24 * 3600);
/// How long an issuing certificate lives.
pub const ISSUER_LIFE: Duration = Duration::from_secs(365 * 24 * 3600);
/// How long a program certificate lives.
pub const PROGRAM_LIFE: Duration = Duration::from_secs(24 * 3600);
/// A program certificate with less than this left is replaced at the next read.
pub const PROGRAM_RENEW_LEFT: Duration = Duration::from_secs(12 * 3600);
/// How long a member's server certificate lives (renewed by the start path that writes it).
pub const MEMBER_SERVER_LIFE: Duration = Duration::from_secs(30 * 24 * 3600);
/// Back-dating of `notBefore`, for clocks a little behind ours.
const SKEW: Duration = Duration::from_secs(300);

/// Why the authority could not be made, read or used. The text names no key material.
#[derive(Debug, thiserror::Error)]
pub enum AuthorityError {
    /// The directory or file could not be made or read.
    #[error("{UNREADABLE}: {path}: {source}")]
    Io {
        /// The path.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
    /// The file is not an authority this binary reads, or names another install.
    #[error("{UNREADABLE}: {path}: {reason}")]
    Corrupt {
        /// The path.
        path: PathBuf,
        /// What is wrong, without key material.
        reason: String,
    },
    /// The file or its directory gives access to anyone but its owner.
    #[error("{UNREADABLE}: {path} has mode {mode:o}; only its owner may read it")]
    Open {
        /// The path.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// The directory holds no authority file ([`Authority::open`]).
    #[error("{MISSING}: {path}")]
    Missing {
        /// The file that is not there.
        path: PathBuf,
    },
    /// A certificate of the authority is past its `notAfter`.
    #[error("{EXPIRED}: the {what} certificate expired at {not_after} (unix seconds)")]
    Expired {
        /// Which certificate.
        what: &'static str,
        /// Its `notAfter`, seconds since the epoch.
        not_after: u64,
    },
    /// A certificate of the authority is before its `notBefore` (the clock is behind the one it was made with).
    #[error(
        "{NOT_YET_VALID}: the {what} certificate is valid from {not_before} (unix seconds); check this machine's clock"
    )]
    NotYetValid {
        /// Which certificate.
        what: &'static str,
        /// Its `notBefore`, seconds since the epoch.
        not_before: u64,
    },
    /// The directory holds another authority than the caller expects ([`Authority::renew`]); nothing was written.
    #[error("{UNREADABLE}: {path}: root {found}, expected {expected}")]
    OtherRoot {
        /// The file.
        path: PathBuf,
        /// The root fingerprint the caller expects.
        expected: String,
        /// The file's root fingerprint.
        found: String,
    },
    /// A name, a key or a certificate could not be built.
    #[error("{BUILD}: {0}")]
    Build(String),
    /// A member's name equals or ends with a name of the program-internal listener.
    #[error(
        "{MEMBER_NAME_REFUSED}: member `{member}` is named like the program listener's `{listener}`"
    )]
    ListenerName {
        /// The member's name.
        member: String,
        /// The listener's name it collides with.
        listener: String,
    },
    /// The bootstrap never issues this program a leaf (`platformd`'s principal is trusted by every member).
    #[error("{PROGRAM_NOT_ISSUABLE}: `{program}` is not issued a certificate for a key it holds")]
    NotIssuable {
        /// The program.
        program: Program,
    },
}

impl AuthorityError {
    /// Whether [`Authority::renew`] mends it: an issuing certificate has ended or is not valid yet (one signed while
    /// the clock was ahead), and the root is valid.
    #[must_use]
    pub fn is_renewable_issuer(&self) -> bool {
        matches!(self, Self::Expired { what, .. } | Self::NotYetValid { what, .. } if *what != "root")
    }
}

fn build_err(e: impl std::fmt::Display) -> AuthorityError {
    AuthorityError::Build(e.to_string())
}

/// One key and its certificate.
struct Issuer {
    what: &'static str,
    key: SigningKey,
    cert: Certificate,
    pem: String,
}

/// The install authority: the root, the program issuing key and the server-certificate key.
pub struct Authority {
    install: String,
    root: Issuer,
    program: Issuer,
    server: Issuer,
}

impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authority")
            .field("install", &self.install)
            .finish_non_exhaustive()
    }
}

/// A leaf certificate and its key, PEM. The key is never in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Issued {
    /// The leaf followed by the certificate that issued it.
    pub chain_pem: String,
    /// The leaf's PKCS#8 key, wiped on drop.
    pub key_pem: Zeroizing<String>,
    /// The leaf's `notAfter`.
    pub not_after: SystemTime,
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued")
            .field("not_after", &self.not_after)
            .finish_non_exhaustive()
    }
}

/// Which program certificates a member's engine takes on its admin service, from the settings it was started with.
/// Later ones are greater; a member started before the manager certificate has none and takes the statements one only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdminTrust {
    /// The statements and the manager certificate: for an engine that caps a user's role at the caller's own.
    Both,
    /// The manager certificate only: for an engine that takes `impersonationRole` and `impersonationDataOnly`.
    Manager,
}

impl AdminTrust {
    /// The recorded word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Manager => "manager",
        }
    }

    /// The trust `word` records; `None` for any other word.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "both" => Some(Self::Both),
            "manager" => Some(Self::Manager),
            _ => None,
        }
    }
}

/// What a member's engine is given so that it takes `platformd`'s program certificates and nothing else: the
/// client trust anchor (the program issuing certificate only, never the root) and the engine settings of CS13 (2).
/// The compute manager's start path writes both (CM-T11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberTrust {
    /// The file content for `krishiv.auth.clientCa`.
    pub program_ca_pem: String,
    /// `krishiv.*` settings, in order, with `<client-ca>` standing for the path the start path writes the PEM to.
    pub settings: Vec<(String, String)>,
}

/// The stand-in for the client-CA path in [`MemberTrust::settings`].
pub const CLIENT_CA_PATH: &str = "<client-ca>";

/// The file's form. Keys are PKCS#8 PEM, certificates PEM.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeysFile {
    version: u32,
    install: String,
    root_key: Zeroizing<String>,
    root_cert: String,
    program_key: Zeroizing<String>,
    program_cert: String,
    server_key: Zeroizing<String>,
    server_cert: String,
}

/// Which certificate a profile builds.
enum Kind {
    Root,
    /// An issuing CA under the root, its EKU.
    Issuing(ObjectIdentifier),
    /// A client leaf with one URI SAN.
    Client(String),
    /// A server leaf with its DNS names (at least one) and, for `platformd`'s own listener only, one URI SAN.
    Server {
        /// The DNS names.
        dns: Vec<String>,
        /// The URI SAN, if any.
        uri: Option<String>,
    },
}

struct Profile {
    subject: Name,
    issuer: Name,
    kind: Kind,
}

impl BuilderProfile for Profile {
    fn get_issuer(&self, _subject: &Name) -> Name {
        self.issuer.clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    fn build_extensions(
        &self,
        spk: SubjectPublicKeyInfoRef<'_>,
        issuer_spk: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> x509_cert::builder::Result<Vec<Extension>> {
        let subject = tbs.subject();
        let mut out: Vec<Extension> = Vec::new();
        let ski = SubjectKeyIdentifier::try_from(spk)?;
        let aki = SubjectKeyIdentifier::try_from(issuer_spk)?;
        let (ca, path_len, usage, eku, san) = match &self.kind {
            Kind::Root => (
                true,
                Some(1),
                KeyUsages::KeyCertSign | KeyUsages::CRLSign,
                None,
                Vec::new(),
            ),
            Kind::Issuing(eku) => (
                true,
                Some(0),
                KeyUsages::KeyCertSign | KeyUsages::CRLSign,
                Some(*eku),
                Vec::new(),
            ),
            Kind::Client(uri) => {
                let uri = Ia5String::new(uri)?;
                (
                    false,
                    None,
                    KeyUsages::DigitalSignature.into(),
                    Some(ID_KP_CLIENT_AUTH),
                    vec![GeneralName::UniformResourceIdentifier(uri)],
                )
            }
            Kind::Server { dns, uri } => {
                let mut san = uri
                    .iter()
                    .map(|uri| Ia5String::new(uri).map(GeneralName::UniformResourceIdentifier))
                    .collect::<Result<Vec<_>, _>>()?;
                for name in dns {
                    san.push(GeneralName::DnsName(Ia5String::new(name)?));
                }
                (
                    false,
                    None,
                    KeyUsages::DigitalSignature.into(),
                    Some(ID_KP_SERVER_AUTH),
                    san,
                )
            }
        };
        out.push(
            BasicConstraints {
                ca,
                path_len_constraint: path_len,
            }
            .to_extension(subject, &out)?,
        );
        out.push(KeyUsage(usage).to_extension(subject, &out)?);
        if let Some(eku) = eku {
            out.push(ExtendedKeyUsage(vec![eku]).to_extension(subject, &out)?);
        }
        if !san.is_empty() {
            out.push(SubjectAltName(san).to_extension(subject, &out)?);
        }
        out.push(ski.to_extension(subject, &out)?);
        out.push(
            AuthorityKeyIdentifier {
                key_identifier: Some(aki.0),
                ..Default::default()
            }
            .to_extension(subject, &out)?,
        );
        Ok(out)
    }
}

/// A fresh P-256 key from the system's random source.
pub(crate) fn new_key() -> Result<SigningKey, AuthorityError> {
    loop {
        let mut bytes = Zeroizing::new([0_u8; 32]);
        getrandom::fill(&mut *bytes).map_err(build_err)?;
        // A value at or above the group order (about 2^-32 of draws) is drawn again.
        if let Ok(key) = SigningKey::from_slice(&*bytes) {
            return Ok(key);
        }
    }
}

fn serial() -> Result<SerialNumber, AuthorityError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(build_err)?;
    // Positive and without a leading zero byte (RFC 5280 4.1.2.2).
    bytes[0] = (bytes[0] & 0x7f) | 0x40;
    SerialNumber::new(&bytes).map_err(build_err)
}

fn validity(now: SystemTime, life: Duration) -> Result<Validity, AuthorityError> {
    let start = now.checked_sub(SKEW).unwrap_or(now);
    let end = now
        .checked_add(life)
        .ok_or_else(|| AuthorityError::Build("validity overflows".into()))?;
    Ok(Validity::new(
        Time::try_from(start).map_err(build_err)?,
        Time::try_from(end).map_err(build_err)?,
    ))
}

fn name(text: &str) -> Result<Name, AuthorityError> {
    Name::from_str(text).map_err(build_err)
}

/// An RFC 4514 attribute value: `,`, `+`, `"`, `\`, `<`, `>`, `;` and `=` refused rather than escaped, so a name
/// never reads two ways; upper case refused too, as a SPIFFE trust domain is lower case.
fn rdn_value(text: &str) -> Result<&str, AuthorityError> {
    let ok = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(text)
    } else {
        Err(AuthorityError::Build(format!(
            "`{text}` is not a name this authority issues for"
        )))
    }
}

/// `text` as one part of a program's SPIFFE path, in the grammar the engine reads (MCP-E3 r3:
/// `[a-z0-9][a-z0-9-]{0,62}`): narrower than [`rdn_value`], whose `.` and `_` it refuses.
fn uri_part(text: &str) -> Result<&str, AuthorityError> {
    let ok = text.len() <= 63 && !text.starts_with('-') && !text.contains(['.', '_']);
    if ok {
        rdn_value(text)
    } else {
        Err(AuthorityError::Build(format!(
            "`{text}` is not a role a member's engine reads"
        )))
    }
}

fn sign(
    profile: Profile,
    subject_key: &SubjectPublicKeyInfoOwned,
    signer: &SigningKey,
    now: SystemTime,
    life: Duration,
) -> Result<(Certificate, String), AuthorityError> {
    let builder = CertificateBuilder::new(
        profile,
        serial()?,
        validity(now, life)?,
        subject_key.clone(),
    )
    .map_err(build_err)?;
    let cert = builder
        .build::<_, DerSignature>(signer)
        .map_err(build_err)?;
    let pem = cert.to_pem(LineEnding::LF).map_err(build_err)?;
    Ok((cert, pem))
}

fn spki(key: &SigningKey) -> Result<SubjectPublicKeyInfoOwned, AuthorityError> {
    SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).map_err(build_err)
}

fn key_pem(key: &SigningKey) -> Result<Zeroizing<String>, AuthorityError> {
    let pem = key.to_pkcs8_pem(LineEnding::LF).map_err(build_err)?;
    Ok(Zeroizing::new(pem.as_str().to_owned()))
}

fn not_after(cert: &Certificate) -> SystemTime {
    cert.tbs_certificate().validity().not_after.to_system_time()
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Refuses `cert` when `now` is before its `notBefore` or past its `notAfter` (both ends inclusive).
fn unexpired(
    cert: &Certificate,
    what: &'static str,
    now: SystemTime,
) -> Result<(), AuthorityError> {
    let start = cert
        .tbs_certificate()
        .validity()
        .not_before
        .to_system_time();
    if now < start {
        return Err(AuthorityError::NotYetValid {
            what,
            not_before: unix_secs(start),
        });
    }
    let end = not_after(cert);
    if now > end {
        return Err(AuthorityError::Expired {
            what,
            not_after: unix_secs(end),
        });
    }
    Ok(())
}

/// The SHA-256 of a certificate's DER, lower-case hex.
fn sha256(cert: &Certificate) -> Result<String, AuthorityError> {
    use sha2::Digest as _;
    use x509_cert::der::Encode as _;
    let der = cert.to_der().map_err(build_err)?;
    Ok(sha2::Sha256::digest(&der)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Syncs `dir` and then its parent, so both the names in `dir` and `dir`'s own name are durable.
pub(crate) fn sync_dir_and_parent(dir: &Path) -> Result<(), AuthorityError> {
    let parent = dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    for path in [dir, parent] {
        fs::File::open(path)
            .and_then(|d| d.sync_all())
            .map_err(|source| AuthorityError::Io {
                path: path.to_path_buf(),
                source,
            })?;
    }
    Ok(())
}

/// Whether `cert` names `root` as its issuer and carries `root`'s signature.
fn signed_by(cert: &Certificate, root: &Issuer) -> bool {
    use p256::ecdsa::signature::Verifier as _;
    use x509_cert::der::Encode as _;
    let Ok(tbs) = cert.tbs_certificate().to_der() else {
        return false;
    };
    let Some(Ok(signature)) = cert.signature().as_bytes().map(DerSignature::try_from) else {
        return false;
    };
    cert.tbs_certificate().issuer() == root.cert.tbs_certificate().subject()
        && root.key.verifying_key().verify(&tbs, &signature).is_ok()
}

/// `rename(2)` with `RENAME_NOREPLACE`: refuses a `to` that is there.
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(io::Error::from)
}

/// Puts `temp` under the name `file`, never replacing a file there (`AlreadyExists` then). `rename` first; a file
/// system without the no-replace flag (`EINVAL`, `ENOSYS`, `EOPNOTSUPP`: the Linux NFS client among them) gets a
/// hard link and the temp name removed, the same guarantee. On an error `temp` may still be there.
pub(crate) fn place_new(
    temp: &Path,
    file: &Path,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match rename(temp, file) {
        Err(e)
            if matches!(
                rustix::io::Errno::from_io_error(&e),
                Some(
                    rustix::io::Errno::INVAL
                        | rustix::io::Errno::NOSYS
                        | rustix::io::Errno::OPNOTSUPP
                )
            ) =>
        {
            fs::hard_link(temp, file)?;
            // The file is in place; a temp name left behind is removed as stale by a later create.
            let _removed = fs::remove_file(temp);
            Ok(())
        }
        other => other,
    }
}

impl Authority {
    /// A new authority for `install` (its id, the `O` of every name and the SPIFFE trust domain), valid from `now`.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when `install` is not a plain name or a certificate cannot be built.
    pub fn create(install: &str, now: SystemTime) -> Result<Self, AuthorityError> {
        let install = rdn_value(install)?.to_owned();
        let root_name = name(&format!("CN=Krishiv install authority,O={install}"))?;
        let root_key = new_key()?;
        let (cert, pem) = sign(
            Profile {
                subject: root_name.clone(),
                issuer: root_name.clone(),
                kind: Kind::Root,
            },
            &spki(&root_key)?,
            &root_key,
            now,
            ROOT_LIFE,
        )?;
        let root = Issuer {
            what: "root",
            key: root_key,
            cert,
            pem,
        };
        let program = Self::issuing(
            &root,
            &install,
            ("program issuing", "program issuing"),
            ID_KP_CLIENT_AUTH,
            now,
        )?;
        let server = Self::issuing(
            &root,
            &install,
            ("server certificates", "server-certificate"),
            ID_KP_SERVER_AUTH,
            now,
        )?;
        Ok(Self {
            install,
            root,
            program,
            server,
        })
    }

    fn issuing(
        root: &Issuer,
        install: &str,
        (cn, what): (&str, &'static str),
        eku: ObjectIdentifier,
        now: SystemTime,
    ) -> Result<Issuer, AuthorityError> {
        let key = new_key()?;
        let (cert, pem) = sign(
            Profile {
                subject: name(&format!("CN=Krishiv {cn},O={install}"))?,
                issuer: root.cert.tbs_certificate().subject().clone(),
                kind: Kind::Issuing(eku),
            },
            &spki(&key)?,
            &root.key,
            now,
            ISSUER_LIFE,
        )?;
        Ok(Issuer {
            what,
            key,
            cert,
            pem,
        })
    }

    /// The earliest `notAfter` of the root and the two issuing certificates: past it the authority is refused at
    /// load, and leaves are cut short to it.
    #[must_use]
    pub fn issuers_not_after(&self) -> SystemTime {
        [&self.root, &self.program, &self.server]
            .into_iter()
            .map(|i| not_after(&i.cert))
            .min()
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }

    /// The SHA-256 of the root certificate's DER, lower-case hex: the authority's fingerprint.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the certificate does not encode.
    pub fn root_sha256(&self) -> Result<String, AuthorityError> {
        sha256(&self.root.cert)
    }

    /// The install id the authority issues for.
    #[must_use]
    pub fn install(&self) -> &str {
        &self.install
    }

    /// The root certificate, PEM: the anchor `platformd` verifies a member's server certificate with.
    #[must_use]
    pub fn root_pem(&self) -> &str {
        &self.root.pem
    }

    /// The program issuing certificate, PEM: the only client anchor a member's engine is given.
    #[must_use]
    pub fn program_ca_pem(&self) -> &str {
        &self.program.pem
    }

    /// The SPIFFE id of `program`'s certificate for `role`: `spiffe://<install>/<program>/<role>`.
    #[must_use]
    pub fn program_uri(&self, program: Program, role: &str) -> String {
        format!("spiffe://{}/{program}/{role}", self.install)
    }

    /// A program certificate for `role`, valid from `now` for [`PROGRAM_LIFE`], with a key made for it.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when `role` is not a plain name or the certificate cannot be built.
    pub fn issue_program(&self, role: &str, now: SystemTime) -> Result<Issued, AuthorityError> {
        self.issue_program_for(role, now, PROGRAM_LIFE)
    }

    /// The SPIFFE id of the data plane's certificate for `role`.
    fn dataplane_uri(&self, role: &str) -> String {
        format!("spiffe://{}/{DATAPLANE}/{role}", self.install)
    }

    /// The data plane's certificate for `role`, under the same issuing key and with the same life as
    /// [`Authority::issue_program`]'s. A member's engine tells the two programs apart by the URI alone: it takes
    /// `platformd`'s word for the principal and asks `platformd` about each session of the data plane's
    /// (`krishiv.auth.program.trustedRoles` and `confirmedRoles`, MCP-E3).
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when `role` is not a role an engine reads in the URI (lowercase letters, digits
    /// and `-`, a letter or digit first, at most 63) or the certificate cannot be built.
    pub fn issue_dataplane(&self, role: &str, now: SystemTime) -> Result<Issued, AuthorityError> {
        let role = uri_part(role)?;
        let subject = name(&format!("CN={DATAPLANE},OU={role},O={}", self.install))?;
        self.leaf(
            &self.program,
            subject,
            Kind::Client(self.dataplane_uri(role)),
            now,
            PROGRAM_LIFE,
        )
    }

    fn issue_program_for(
        &self,
        role: &str,
        now: SystemTime,
        life: Duration,
    ) -> Result<Issued, AuthorityError> {
        let role = rdn_value(role)?;
        let subject = name(&format!("CN=platformd,OU={role},O={}", self.install))?;
        self.leaf(
            &self.program,
            subject,
            Kind::Client(self.program_uri(Program::Platformd, role)),
            now,
            life,
        )
    }

    /// The server certificate of member `member` (its compute name, the only DNS name in it), under the
    /// server-certificate key, valid from `now` for [`MEMBER_SERVER_LIFE`]. A member named like one of
    /// `listeners` (the program-internal listener's DNS names), equal or ending with `.<name>`, is refused: no
    /// member leaf ever carries the listener's name.
    ///
    /// # Errors
    /// [`AuthorityError::ListenerName`] for such a name; [`AuthorityError::Build`] when `member` is not a plain
    /// name or the certificate cannot be built.
    pub fn issue_member_server(
        &self,
        member: &str,
        listeners: &ListenerNames,
        now: SystemTime,
    ) -> Result<Issued, AuthorityError> {
        let member = rdn_value(member)?;
        listeners.refuse_member(member)?;
        let subject = name(&format!("CN={member},O={}", self.install))?;
        self.leaf(
            &self.server,
            subject,
            Kind::Server {
                dns: vec![member.to_owned()],
                uri: None,
            },
            now,
            MEMBER_SERVER_LIFE,
        )
    }

    fn leaf(
        &self,
        issuer: &Issuer,
        subject: Name,
        kind: Kind,
        now: SystemTime,
        life: Duration,
    ) -> Result<Issued, AuthorityError> {
        let key = new_key()?;
        let (chain_pem, not_after) =
            self.leaf_for_key(issuer, subject, kind, &spki(&key)?, now, life)?;
        Ok(Issued {
            chain_pem,
            key_pem: key_pem(&key)?,
            not_after,
        })
    }

    /// A leaf for `key` (the caller holds its private half), its chain PEM and `notAfter`.
    fn leaf_for_key(
        &self,
        issuer: &Issuer,
        subject: Name,
        kind: Kind,
        key: &SubjectPublicKeyInfoOwned,
        now: SystemTime,
        life: Duration,
    ) -> Result<(String, SystemTime), AuthorityError> {
        unexpired(&issuer.cert, issuer.what, now)?;
        // A leaf never outlives its issuer.
        let left = not_after(&issuer.cert)
            .duration_since(now)
            .unwrap_or(Duration::ZERO);
        let life = life.min(left);
        let (cert, pem) = sign(
            Profile {
                subject,
                issuer: issuer.cert.tbs_certificate().subject().clone(),
                kind,
            },
            key,
            &issuer.key,
            now,
            life,
        )?;
        Ok((format!("{pem}{}", issuer.pem), not_after(&cert)))
    }

    /// The trust a member's engine is given for `platformd`'s two certificates (CS13 (2)): client certificates
    /// required, anchored at the program issuing certificate. The statements URI may only impersonate
    /// [`STATEMENTS_GROUP`] (role [`STATEMENTS_ROLE`]) and [`WRITES_GROUP`] (role [`ENGINE_ROLE`]); the manager URI has
    /// [`ENGINE_ROLE`] and no principal entry, so it acts for nobody. `trust` says what else the statements URI has.
    /// Flight SQL is off: it shares the member's listener and nothing calls it.
    #[must_use]
    pub fn member_trust(&self, trust: AdminTrust) -> MemberTrust {
        let statements = self.program_uri(Program::Platformd, ROLE_STATEMENTS);
        let manager = self.program_uri(Program::Platformd, ROLE_MANAGER);
        let principal = |key: &str| format!("krishiv.auth.principals.{statements}.{key}");
        let mut settings = vec![
            (
                "krishiv.auth.clientCertificates".to_owned(),
                "required".to_owned(),
            ),
            (
                "krishiv.auth.clientCa".to_owned(),
                format!("file:{CLIENT_CA_PATH}"),
            ),
        ];
        let admin = format!("krishiv.auth.roles.{ENGINE_ROLE}");
        match trust {
            AdminTrust::Both => settings.push((admin, format!("{statements},{manager}"))),
            // The two principal keys below are an engine's that caps the impersonated role; no pinned engine has them
            // yet. Check both names against that engine when it is pinned.
            AdminTrust::Manager => settings.extend([
                (admin, manager),
                (
                    format!("krishiv.auth.roles.{SESSION_ROLE}"),
                    statements.clone(),
                ),
                (principal("impersonationRole"), ENGINE_ROLE.to_owned()),
                (principal("impersonationDataOnly"), "true".to_owned()),
            ]),
        }
        settings.extend([
            (principal("privileges"), "impersonate".to_owned()),
            (
                principal("impersonates"),
                format!("group:{STATEMENTS_GROUP},group:{WRITES_GROUP}"),
            ),
            (
                format!("krishiv.auth.impersonation.roles.{STATEMENTS_ROLE}"),
                STATEMENTS_GROUP.to_owned(),
            ),
            (
                format!("krishiv.auth.impersonation.roles.{ENGINE_ROLE}"),
                WRITES_GROUP.to_owned(),
            ),
            (FLIGHT_SQL_KEY.to_owned(), "false".to_owned()),
        ]);
        MemberTrust {
            program_ca_pem: self.program.pem.clone(),
            settings,
        }
    }

    /// The authority in `dir`, which must be there: never makes one. For a caller that knows an authority was
    /// made (its creation is recorded).
    ///
    /// # Errors
    /// [`AuthorityError::Missing`] when there is no file; otherwise as [`Authority::load_or_create`].
    pub fn open(dir: &Path, install: &str, now: SystemTime) -> Result<Self, AuthorityError> {
        Self::open_with(dir, install, now, true)
    }

    /// As [`Authority::open`]; `issuers_checked` as in [`Authority::load_with`].
    fn open_with(
        dir: &Path,
        install: &str,
        now: SystemTime,
        issuers_checked: bool,
    ) -> Result<Self, AuthorityError> {
        let file = dir.join(KEYS_FILE);
        owner_only(
            dir,
            &fs::metadata(dir).map_err(|source| match source.kind() {
                io::ErrorKind::NotFound => AuthorityError::Missing { path: file.clone() },
                _ => AuthorityError::Io {
                    path: dir.to_path_buf(),
                    source,
                },
            })?,
        )?;
        match Self::load_with(&file, install, now, issuers_checked) {
            Err(AuthorityError::Io { source, path })
                if source.kind() == io::ErrorKind::NotFound =>
            {
                Err(AuthorityError::Missing { path })
            }
            other => other,
        }
    }

    /// The authority in `dir`, made there (with the directory) when there is none. `true` with it when this call
    /// made it.
    ///
    /// # Errors
    /// [`AuthorityError`] when the directory or file cannot be made or read, the file is open to others, is not
    /// a version this binary reads or names another install. Never replaces a file that is there.
    pub fn load_or_create(
        dir: &Path,
        install: &str,
        now: SystemTime,
    ) -> Result<(Self, bool), AuthorityError> {
        Self::load_or_create_with(dir, install, now, &rename_noreplace)
    }

    /// As [`Authority::load_or_create`], the final step `rename` (tests inject a file system without the flag).
    fn load_or_create_with(
        dir: &Path,
        install: &str,
        now: SystemTime,
        rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    ) -> Result<(Self, bool), AuthorityError> {
        let io_err = |path: &Path| {
            let path = path.to_path_buf();
            move |source| AuthorityError::Io { path, source }
        };
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(dir)(e)),
        }
        owner_only(dir, &fs::metadata(dir).map_err(io_err(dir))?)?;
        let file = dir.join(KEYS_FILE);
        match Self::load(&file, install, now) {
            Err(AuthorityError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
            // A file another start placed may not be durable yet (it can stop before its sync): the caller records
            // this authority's fingerprint, so its name must survive a crash first.
            other => {
                let authority = other?;
                sync_dir_and_parent(dir)?;
                return Ok((authority, false));
            }
        }
        remove_stale_temps(dir, TEMP_PREFIX, now);
        let made = Self::create(install, now)?;
        // Written under a fresh name, then put under the final one without replacing ([`place_new`]): a file that
        // is there (a concurrent start's) is refused, and a crash leaves no half-written authority under the final
        // name.
        let temp = made.write_temp(dir)?;
        let renamed = place_new(&temp, &file, rename);
        if renamed.is_err() {
            let _removed = fs::remove_file(&temp);
        }
        // The name is durable only once the directory is, and the directory's own name once its parent is.
        let synced = sync_dir_and_parent(dir);
        match renamed {
            Ok(()) => {
                synced?;
                Ok((made, true))
            }
            // Another start made it first: theirs is the authority, once its name is durable too.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let authority = Self::load(&file, install, now)?;
                synced?;
                Ok((authority, false))
            }
            Err(e) => Err(io_err(&file)(e)),
        }
    }

    /// Writes this authority's file under a fresh temp name in `dir` (mode `0600`, synced) and returns the name. A
    /// failed write leaves no temp file.
    fn write_temp(&self, dir: &Path) -> Result<PathBuf, AuthorityError> {
        let text = Zeroizing::new(serde_json::to_vec_pretty(&self.to_file()?).map_err(build_err)?);
        let mut suffix = [0_u8; 8];
        getrandom::fill(&mut suffix).map_err(build_err)?;
        let temp = dir.join(format!("{TEMP_PREFIX}{}", u64::from_le_bytes(suffix)));
        let failed = |source| AuthorityError::Io {
            path: temp.clone(),
            source,
        };
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(failed)?;
        if let Err(source) = out.write_all(&text).and_then(|()| out.sync_all()) {
            let _removed = fs::remove_file(&temp);
            return Err(failed(source));
        }
        Ok(temp)
    }

    fn load(file: &Path, install: &str, now: SystemTime) -> Result<Self, AuthorityError> {
        Self::load_with(file, install, now, true)
    }

    /// As [`Authority::load`]; with `issuers_checked` false an ended issuing certificate is read (the root's end is
    /// always refused), for [`Authority::renew`].
    fn load_with(
        file: &Path,
        install: &str,
        now: SystemTime,
        issuers_checked: bool,
    ) -> Result<Self, AuthorityError> {
        let corrupt = |reason: &str| AuthorityError::Corrupt {
            path: file.to_path_buf(),
            reason: reason.to_owned(),
        };
        let io_err = |source| AuthorityError::Io {
            path: file.to_path_buf(),
            source,
        };
        // Opened without waiting (a FIFO would otherwise block until a writer comes), then the handle itself is
        // checked: a regular file, owner-only.
        let mut handle = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
            .open(file)
            .map_err(io_err)?;
        let meta = handle.metadata().map_err(io_err)?;
        if !meta.is_file() {
            return Err(corrupt("not a regular file"));
        }
        owner_only(file, &meta)?;
        let mut text = Zeroizing::new(Vec::new());
        io::Read::read_to_end(&mut handle, &mut text).map_err(io_err)?;
        let read: KeysFile =
            serde_json::from_slice(&text).map_err(|_| corrupt("not an authority file"))?;
        if read.version != KEYS_VERSION {
            return Err(corrupt(&format!(
                "version {} (this binary reads {KEYS_VERSION})",
                read.version
            )));
        }
        if read.install != install {
            return Err(corrupt("the file is another install's authority"));
        }
        let issuer =
            |key: &str, cert: &str, what: &'static str| -> Result<Issuer, AuthorityError> {
                let key =
                    SigningKey::from_pkcs8_pem(key).map_err(|_| corrupt(&format!("{what} key")))?;
                let parsed = Certificate::from_pem(cert)
                    .map_err(|_| corrupt(&format!("{what} certificate")))?;
                if *parsed.tbs_certificate().subject_public_key_info() != spki(&key)? {
                    return Err(corrupt(&format!("{what} certificate is not its key's")));
                }
                if issuers_checked || what == "root" {
                    unexpired(&parsed, what, now)?;
                }
                Ok(Issuer {
                    what,
                    key,
                    cert: parsed,
                    pem: cert.to_owned(),
                })
            };
        let root = issuer(&read.root_key, &read.root_cert, "root")?;
        let program = issuer(&read.program_key, &read.program_cert, "program issuing")?;
        let server = issuer(&read.server_key, &read.server_cert, "server-certificate")?;
        // The root's fingerprint is what the install records, so the issuers must be the root's own: a restore
        // that mixes in another authority's intact issuer pair is refused here.
        for issued in [&program, &server] {
            if !signed_by(&issued.cert, &root) {
                return Err(corrupt(&format!(
                    "the {} certificate is not signed by this root",
                    issued.what
                )));
            }
        }
        Ok(Self {
            install: read.install.clone(),
            root,
            program,
            server,
        })
    }

    fn to_file(&self) -> Result<KeysFile, AuthorityError> {
        Ok(KeysFile {
            version: KEYS_VERSION,
            install: self.install.clone(),
            root_key: key_pem(&self.root.key)?,
            root_cert: self.root.pem.clone(),
            program_key: key_pem(&self.program.key)?,
            program_cert: self.program.pem.clone(),
            server_key: key_pem(&self.server.key)?,
            server_cert: self.server.pem.clone(),
        })
    }
}

/// The prefix of a file being written before it is renamed to [`KEYS_FILE`].
const TEMP_PREFIX: &str = ".keys.json.";
/// A temp file older than this is a crashed start's, not a concurrent one's.
const STALE_TEMP: Duration = Duration::from_secs(600);

/// Writes `text` to the new key file `name` in `dir`: owner-only and synced under a fresh temp name first, then put
/// in place without replacing. `false` when a file of that name is there by then: another start made it first.
pub(crate) fn write_new_key(
    dir: &Path,
    name: &str,
    temp_prefix: &str,
    text: &[u8],
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> Result<bool, AuthorityError> {
    let io_err = |path: &Path| {
        let path = path.to_path_buf();
        move |source| AuthorityError::Io { path, source }
    };
    let file = dir.join(name);
    let mut suffix = [0_u8; 8];
    getrandom::fill(&mut suffix).map_err(build_err)?;
    let temp = dir.join(format!("{temp_prefix}{}", u64::from_le_bytes(suffix)));
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io_err(&temp))?;
    let written = out.write_all(text).and_then(|()| out.sync_all());
    drop(out);
    let renamed = written.and_then(|()| place_new(&temp, &file, rename));
    if renamed.is_err() {
        let _removed = fs::remove_file(&temp);
    }
    let synced = fs::File::open(dir).and_then(|d| d.sync_all());
    match renamed {
        Ok(()) => synced.map(|()| true).map_err(io_err(dir)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(io_err(&file)(e)),
    }
}

/// Removes the temp files `prefix…` of `dir` older than [`STALE_TEMP`] that a crashed start left (each holds private
/// keys). Best effort: one that cannot be read or removed is left.
pub(crate) fn remove_stale_temps(dir: &Path, prefix: &str, now: SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(prefix))
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > STALE_TEMP));
        if stale {
            let _removed = fs::remove_file(entry.path());
        }
    }
}

/// Refuses a path whose group or other bits are set, or that another user owns.
pub(crate) fn owner_only(path: &Path, meta: &fs::Metadata) -> Result<(), AuthorityError> {
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 || meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(AuthorityError::Open {
            path: path.to_path_buf(),
            mode,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
        let old =
            authority.issue_program(ROLE_STATEMENTS, now - Duration::from_secs(2 * 86_400))?;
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
        let basic =
            BasicConstraints::from_der(ext(&cert, ID_CE_BASIC_CONSTRAINTS).ok_or("no basic")?)?;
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
        let basic =
            BasicConstraints::from_der(ext(&cert, ID_CE_BASIC_CONSTRAINTS).ok_or("no basic")?)?;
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
}
