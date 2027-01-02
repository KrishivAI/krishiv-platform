// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The agent on a TCP port: who gets in by their certificate, on which channel, and that both channels work there.

use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::str::FromStr as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krishiv_sandbox_protocol::{
    Bytes, ControlReply, DataReply, DataRequest, Endpoint, GetFile, ListFiles, Open, OpenData,
    PutFile, Refusal, RefusalCode, Sensitive, VERSION, encode,
};
use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use sha2 as _;
use x509_cert::TbsCertificate;
use x509_cert::builder::profile::BuilderProfile;
use x509_cert::builder::{Builder as _, CertificateBuilder};
use x509_cert::der::EncodePem as _;
use x509_cert::der::asn1::Ia5String;
use x509_cert::der::oid::db::rfc5280::ID_KP_CLIENT_AUTH;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, SubjectAltName};
use x509_cert::ext::{Extension, ToExtension as _};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::{SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
use x509_cert::time::{Time, Validity};

use super::support::{CONTROL, Connection, PATIENCE, Sandbox, bootstrap, control, exec, sh, until};

const MANAGER: &str = "spiffe://install/platformd/api";
const INGRESS: &str = "spiffe://install/platformd/ingress";
const HOUR: Duration = Duration::from_secs(3600);

struct Profile {
    issuer: Name,
    subject: Name,
    is_authority: bool,
    names: Vec<String>,
}

impl BuilderProfile for Profile {
    fn get_issuer(&self, _: &Name) -> Name {
        self.issuer.clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    fn build_extensions(
        &self,
        _: SubjectPublicKeyInfoRef<'_>,
        _: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> x509_cert::builder::Result<Vec<Extension>> {
        let subject = tbs.subject();
        let mut out = Vec::new();
        let constraints = BasicConstraints {
            ca: self.is_authority,
            path_len_constraint: None,
        };
        out.push(constraints.to_extension(subject, &out)?);
        if !self.names.is_empty() {
            let usage = ExtendedKeyUsage(vec![ID_KP_CLIENT_AUTH]);
            out.push(usage.to_extension(subject, &out)?);
            let names = self
                .names
                .iter()
                .map(|name| GeneralName::UniformResourceIdentifier(Ia5String::new(name).unwrap()));
            out.push(SubjectAltName(names.collect()).to_extension(subject, &out)?);
        }
        Ok(out)
    }
}

/// A key and its certificate, as PEM.
struct Shown {
    certificate: String,
    key: String,
}

struct Authority {
    key: SigningKey,
    name: Name,
}

impl Authority {
    fn new(number: u8) -> Self {
        Self {
            key: SigningKey::from_slice(&[number; 32]).unwrap(),
            name: Name::from_str(&format!("CN=authority {number}")).unwrap(),
        }
    }

    fn sign(&self, key: &SigningKey, profile: Profile, until: SystemTime) -> Shown {
        let validity = Validity::new(
            Time::try_from(UNIX_EPOCH + HOUR).unwrap(),
            Time::try_from(until).unwrap(),
        );
        let certificate = CertificateBuilder::new(
            profile,
            SerialNumber::new(&[1]).unwrap(),
            validity,
            SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).unwrap(),
        )
        .unwrap()
        .build::<_, DerSignature>(&self.key)
        .unwrap();
        Shown {
            certificate: certificate.to_pem(LineEnding::LF).unwrap(),
            key: key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string(),
        }
    }

    /// Its own certificate.
    fn certificate(&self) -> String {
        let profile = Profile {
            issuer: self.name.clone(),
            subject: self.name.clone(),
            is_authority: true,
            names: Vec::new(),
        };
        let until = SystemTime::now() + HOUR;
        self.sign(&self.key, profile, until).certificate
    }

    fn issue(&self, names: &[&str], until: SystemTime) -> Shown {
        let profile = Profile {
            issuer: self.name.clone(),
            subject: Name::from_str("CN=caller").unwrap(),
            is_authority: false,
            names: names.iter().map(|&name| name.to_owned()).collect(),
        };
        self.sign(&SigningKey::from_slice(&[99; 32]).unwrap(), profile, until)
    }

    fn role(&self, name: &str) -> Shown {
        self.issue(&[name], SystemTime::now() + HOUR)
    }
}

/// Takes one certificate and no other, as the manager does.
#[derive(Debug)]
struct Exactly(CertificateDer<'static>, Arc<CryptoProvider>);

impl ServerCertVerifier for Exactly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        assert_eq!(*end_entity, self.0);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        panic!("TLS 1.2")
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.1.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.signature_verification_algorithms.supported_schemes()
    }
}

type Client = StreamOwned<ClientConnection, TcpStream>;

/// An agent on a TCP port of its own.
struct Remote {
    _sandbox: Sandbox,
    address: SocketAddr,
    authority: Authority,
    certificate: CertificateDer<'static>,
}

impl Remote {
    fn start() -> Self {
        Self::with(Some(INGRESS), true)
    }

    fn with(data: Option<&str>, local_callers: bool) -> Self {
        let authority = Authority::new(7);
        let own = Authority::new(8).role("spiffe://install/agent");
        let address = address();
        let sandbox = Sandbox::start(|c| {
            c.endpoint = Endpoint::Tls {
                address,
                toward: None,
                certificate: own.certificate.clone(),
                key: Sensitive::new(own.key),
                client_ca: authority.certificate(),
                control: MANAGER.to_owned(),
                data: data.map(str::to_owned),
                local_callers,
            };
        });
        Self {
            _sandbox: sandbox,
            address,
            authority,
            certificate: CertificateDer::from_pem_slice(own.certificate.as_bytes()).unwrap(),
        }
    }

    fn client(&self, shown: Option<&Shown>) -> Client {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = Exactly(self.certificate.clone(), Arc::clone(&provider));
        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier));
        let config = match shown {
            None => config.with_no_client_auth(),
            Some(shown) => {
                let certificate = CertificateDer::from_pem_slice(shown.certificate.as_bytes());
                let key = PrivateKeyDer::from_pem_slice(shown.key.as_bytes());
                config
                    .with_client_auth_cert(vec![certificate.unwrap()], key.unwrap())
                    .unwrap()
            }
        };
        let socket = until(|| TcpStream::connect(self.address).ok());
        socket.set_read_timeout(Some(PATIENCE)).unwrap();
        let name = ServerName::try_from("agent").unwrap();
        StreamOwned::new(
            ClientConnection::new(Arc::new(config), name).unwrap(),
            socket,
        )
    }

    fn connect(&self, role: &str) -> Connection {
        Connection::over(self.client(Some(&self.authority.role(role))))
    }

    /// The first control connection, which gives the identity.
    fn first_control(&self) -> Connection {
        let mut connection = self.connect(MANAGER);
        let reply = connection.open_control(bootstrap());
        assert!(matches!(reply, ControlReply::Opened(_)), "{reply:?}");
        connection.give_identity();
        connection
    }

    fn data(&self) -> Connection {
        let mut connection = self.connect(INGRESS);
        let reply = connection.open_data();
        assert!(matches!(reply, DataReply::Opened(_)), "{reply:?}");
        connection
    }

    /// Checks that a caller gets no byte, not even a refusal.
    #[track_caller]
    fn says_nothing_to(&self, shown: Option<&Shown>) {
        let mut client = self.client(shown);
        let open = encode(&krishiv_sandbox_protocol::ControlRequest::Open(Open {
            version: VERSION,
            sandbox: super::support::NAME.to_owned(),
            credential: bootstrap(),
        }));
        // In TLS 1.3 a client learns only after its first bytes that it was not let in.
        let _ = client.write_all(&open.unwrap());
        let _ = client.flush();
        match client.read(&mut [0; 64]) {
            Ok(0) => {}
            Ok(n) => panic!("{n} bytes"),
            Err(e) => assert!(
                !matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ),
                "it neither answered nor closed"
            ),
        }
    }
}

/// A loopback address of this process's own, so that no two tests meet on a port.
fn address() -> SocketAddr {
    static NEXT: AtomicU16 = AtomicU16::new(7443);
    let [_, high, middle, low] = std::process::id().to_be_bytes();
    let ip = Ipv4Addr::new(127, 64 + (high ^ middle) % 64, middle, low);
    SocketAddr::new(IpAddr::V4(ip), NEXT.fetch_add(1, Ordering::Relaxed))
}

#[track_caller]
fn assert_not_allowed(refusal: &Refusal) {
    assert_eq!(refusal.code, RefusalCode::NotAllowed, "{refusal:?}");
}

#[test]
fn both_channels_work() {
    let remote = Remote::start();
    let mut first = remote.first_control();
    assert!(!first.status().busy);

    let mut data = remote.data();
    data.send(&DataRequest::Exec(exec(sh("echo out; echo err >&2"))));
    let output = data.finish();
    assert_eq!(output.stderr, "err\n");
    assert_eq!(output.ok(), "out\n");

    let mut later = remote.connect(MANAGER);
    let reply = later.open_control(control());
    assert!(matches!(reply, ControlReply::Opened(_)), "{reply:?}");
}

#[test]
fn a_large_output_arrives_whole() {
    let remote = Remote::start();
    let _first = remote.first_control();
    let mut data = remote.data();
    data.send(&DataRequest::Exec(exec(sh(
        "head -c 5000000 /dev/zero | tr '\\0' x",
    ))));
    assert_eq!(data.finish().ok().len(), 5_000_000);
}

#[test]
fn who_shows_no_certificate_of_the_platform_hears_nothing() {
    let remote = Remote::start();
    let later = SystemTime::now() + HOUR;
    remote.says_nothing_to(None);
    remote.says_nothing_to(Some(&Authority::new(9).role(MANAGER)));
    // An authority that only has the right name.
    let mut pretender = Authority::new(9);
    pretender.name = remote.authority.name.clone();
    remote.says_nothing_to(Some(&pretender.role(MANAGER)));
    let expired = SystemTime::now() - Duration::from_secs(60);
    remote.says_nothing_to(Some(&remote.authority.issue(&[MANAGER], expired)));
    for names in [
        &["spiffe://install/platformd/worker"][..],
        &["spiffe://install/platformd/api/"],
        &["spiffe://other/platformd/api"],
        &[MANAGER, INGRESS],
        &[],
    ] {
        remote.says_nothing_to(Some(&remote.authority.issue(names, later)));
    }
    // None of them used the first credential up.
    let _first = remote.first_control();
}

#[test]
fn a_role_opens_its_own_channel_only() {
    let remote = Remote::start();
    match remote.connect(INGRESS).open_control(bootstrap()) {
        ControlReply::Refused(refusal) => assert_not_allowed(&refusal),
        other => panic!("{other:?}"),
    }
    let _first = remote.first_control();
    match remote.connect(MANAGER).open_data() {
        DataReply::Refused(refusal) => assert_not_allowed(&refusal),
        other => panic!("{other:?}"),
    }
}

/// Puts one small file into the home.
fn put(remote: &Remote, role: &str, credential: Option<&str>) -> Option<DataReply> {
    let mut connection = remote.connect(role);
    let reply = connection.open_data_with(credential);
    assert!(matches!(reply, DataReply::Opened(_)), "{reply:?}");
    let file = PutFile {
        path: "in/data".to_owned(),
        size: 3,
        mode: 0o600,
    };
    connection.put(file, &[b"new"])
}

#[test]
fn only_the_manager_puts_a_file_before_the_identity() {
    let session = Remote::start();
    let mut first = session.connect(MANAGER);
    let reply = first.open_control(bootstrap());
    assert!(matches!(reply, ControlReply::Opened(_)), "{reply:?}");
    // Also not with the credential: the ingress has no control channel.
    for credential in [None, Some(CONTROL)] {
        match put(&session, INGRESS, credential) {
            Some(DataReply::Refused(refusal)) => assert_eq!(refusal.code, RefusalCode::NotReady),
            other => panic!("{credential:?}: {other:?}"),
        }
    }
    first.give_identity();
    assert_eq!(put(&session, INGRESS, None), Some(DataReply::Done));

    // A task whose files the manager moves: one name for both channels.
    let task = Remote::with(Some(MANAGER), true);
    let mut first = task.connect(MANAGER);
    let reply = first.open_control(bootstrap());
    assert!(matches!(reply, ControlReply::Opened(_)), "{reply:?}");
    assert_eq!(put(&task, MANAGER, Some(CONTROL)), Some(DataReply::Done));
}

/// The manager's certificate opens the channels of every sandbox, so it is not enough for what is in one.
#[test]
fn the_managers_certificate_alone_opens_no_data_channel() {
    let task = Remote::with(Some(MANAGER), true);
    let not_opened =
        |credential: Option<&str>| match task.connect(MANAGER).open_data_with(credential) {
            DataReply::Refused(refusal) => assert_not_allowed(&refusal),
            other => panic!("{credential:?}: {other:?}"),
        };
    // Before the first control connection no credential is right.
    for credential in [None, Some(CONTROL), Some("")] {
        not_opened(credential);
    }
    let _first = task.first_control();
    for credential in [None, Some("wrong"), Some("")] {
        not_opened(credential);
    }
    let reply = task.connect(MANAGER).open_data_with(Some(CONTROL));
    assert!(matches!(reply, DataReply::Opened(_)), "{reply:?}");
}

/// Files of the home, in and out, and nothing else: no command, no list, no server and no other place.
#[test]
fn the_manager_only_moves_files_of_the_home() {
    let task = Remote::with(Some(MANAGER), true);
    let _first = task.first_control();
    let ask = |request: &DataRequest| {
        let mut connection = task.connect(MANAGER);
        let reply = connection.open_data_with(Some(CONTROL));
        assert!(matches!(reply, DataReply::Opened(_)), "{reply:?}");
        connection.send(request);
        connection.next()
    };
    let get = |path: &str| {
        DataRequest::Get(GetFile {
            path: path.to_owned(),
            max_size: 100,
        })
    };
    let requests = [
        DataRequest::Exec(exec(sh("true"))),
        get("/etc/hostname"),
        DataRequest::List(ListFiles {
            path: "/".to_owned(),
            max_entries: 1,
        }),
        DataRequest::Put(PutFile {
            path: "/tmp/of-the-manager".to_owned(),
            size: 0,
            mode: 0o600,
        }),
        DataRequest::Connect,
    ];
    for request in &requests {
        match ask(request) {
            Some(DataReply::Refused(refusal)) => assert_not_allowed(&refusal),
            other => panic!("{request:?}: {other:?}"),
        }
    }
    assert_eq!(put(&task, MANAGER, Some(CONTROL)), Some(DataReply::Done));
    let reply = ask(&get("in/data"));
    assert!(matches!(reply, Some(DataReply::Chunk(_))), "{reply:?}");
}

#[test]
fn without_a_role_for_data_nobody_gets_any() {
    let remote = Remote::with(None, true);
    let _first = remote.first_control();
    remote.says_nothing_to(Some(&remote.authority.role(INGRESS)));
}

/// User code has no certificate, but it could hold every opening place with silent connections.
#[test]
fn a_caller_from_inside_is_closed_before_the_handshake() {
    let remote = Remote::with(Some(INGRESS), false);
    let mut socket = until(|| TcpStream::connect(remote.address).ok());
    // Shorter than the time a caller has to show who they are.
    let patience = std::time::Duration::from_secs(5);
    socket.set_read_timeout(Some(patience)).unwrap();
    assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
    remote.says_nothing_to(Some(&remote.authority.role(MANAGER)));
}

#[test]
fn a_refusal_arrives_although_the_caller_sends_on() {
    let remote = Remote::start();
    let _first = remote.first_control();
    let mut connection = remote.connect(MANAGER);
    connection.send(&DataRequest::Open(OpenData {
        version: VERSION,
        sandbox: super::support::NAME.to_owned(),
        control: None,
    }));
    let piece = DataRequest::Chunk(Bytes(vec![0; 8192]));
    for _ in 0..200 {
        connection.send(&piece);
    }
    match connection.next() {
        Some(DataReply::Refused(refusal)) => assert_not_allowed(&refusal),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_caller_who_goes_takes_the_command_along() {
    let remote = Remote::start();
    let _first = remote.first_control();
    let mut data = remote.data();
    data.send(&DataRequest::Exec(exec(sh("echo $$; exec sleep 300"))));
    let Some(DataReply::Stdout(Bytes(pid))) = data.next() else {
        panic!("no process id");
    };
    let process = format!("/proc/{}", String::from_utf8(pid).unwrap().trim());
    assert!(std::path::Path::new(&process).exists());
    drop(data);
    until(|| (!std::path::Path::new(&process).exists()).then_some(()));
}

#[test]
fn it_does_not_start_with_a_key_that_is_not_its_certificates() {
    let authority = Authority::new(7);
    let mut sandbox = Sandbox::start(|c| {
        c.endpoint = Endpoint::Tls {
            address: address(),
            toward: None,
            certificate: authority.role("spiffe://install/agent").certificate,
            key: Sensitive::new(authority.key.to_pkcs8_pem(LineEnding::LF).unwrap().as_str()),
            client_ca: authority.certificate(),
            control: MANAGER.to_owned(),
            data: None,
            local_callers: true,
        };
    });
    assert_eq!(sandbox.exit().code(), Some(3));
}
