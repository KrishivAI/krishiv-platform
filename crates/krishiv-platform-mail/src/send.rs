// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The exchange with a mail server: the judged address, TLS, the sign-in, the message, each step with its own
//! [`Reason`], all of it within one deadline.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use krishiv_platform_outbound::address::{Class, classify};
use krishiv_platform_outbound::client::{tls_config_with_tls12, webpki_roots};
use krishiv_platform_outbound::{Dial, OutboundError, Resolve, Rules, SystemResolver, TcpDial};
use lettre::transport::smtp::Error;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{
    AsyncSmtpConnection, AsyncTokioStream, Certificate, CertificateStore, TlsParameters,
};
use lettre::transport::smtp::commands::{Data, Mail as MailFrom, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailParameter};
use lettre::transport::smtp::response::{Response, Severity};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, ServerName};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::message::{Mail, Unwritable, compose};
use crate::server::{Encryption, Server};

/// The time one mail may take, from the name's resolution to the server's word that it has the message.
const DEADLINE: Duration = Duration::from_secs(10);

/// The time the goodbye may take after that; no caller waits for it.
const GOODBYE: Duration = Duration::from_millis(500);

/// Why a mail was not sent: a closed list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The settings are not accepted (any more): the operator took the host off the list, for one.
    Settings,
    /// The server's name has no address.
    Unresolved,
    /// The server's address is one that may not be reached.
    AddressRefused,
    /// No connection, or it ended early.
    Connect,
    /// The server offers no TLS, or its certificate is not trusted or is for another name.
    Tls,
    /// The server did not accept the user name and password.
    SignIn,
    /// The server does not take mail from the sender's address.
    SenderRefused,
    /// The server does not take mail for the recipient's address.
    RecipientRefused,
    /// The server did not take the message.
    MessageRefused,
    /// No answer in time.
    Timeout,
    /// The server's reply is not one the exchange allows.
    Protocol,
}

/// A mail that was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the mail was not sent: {reason:?} {code:?}")]
pub struct Failure {
    /// The step that failed.
    pub reason: Reason,
    /// The reply's number, when the server refused.
    pub code: Option<u16>,
    /// The message was given to the server, which did not refuse it: it may arrive all the same.
    pub maybe_taken: bool,
}

impl From<Reason> for Failure {
    fn from(reason: Reason) -> Self {
        Self {
            reason,
            code: None,
            maybe_taken: false,
        }
    }
}

/// Whose certificates are trusted.
#[derive(Debug, Clone, Default)]
pub enum Trust {
    /// The public certificate authorities.
    #[default]
    Public,
    /// One authority (DER): a test's own.
    Only(Vec<u8>),
}

/// Sends mail over the outbound address rule.
#[derive(Debug, Clone)]
pub struct Sender {
    rules: Rules,
    resolver: Arc<dyn Resolve>,
    dial: Arc<dyn Dial>,
    trust: Trust,
    deadline: Duration,
    goodbye: Duration,
}

impl Sender {
    /// A sender under `rules` over the system's resolver, plain TCP and the public certificate authorities.
    #[must_use]
    pub fn new(rules: Rules) -> Self {
        Self::with_parts(
            rules,
            Arc::new(SystemResolver),
            Arc::new(TcpDial),
            Trust::Public,
            DEADLINE,
        )
    }

    /// A sender with every part given: a test's resolver, dial, authority and deadline.
    #[must_use]
    pub fn with_parts(
        rules: Rules,
        resolver: Arc<dyn Resolve>,
        dial: Arc<dyn Dial>,
        trust: Trust,
        deadline: Duration,
    ) -> Self {
        Self {
            rules,
            resolver,
            dial,
            trust,
            deadline,
            goodbye: GOODBYE,
        }
    }

    /// The same sender, which waits this long for the answer to its goodbye: a test's own time.
    #[must_use]
    pub fn with_goodbye(self, goodbye: Duration) -> Self {
        Self { goodbye, ..self }
    }

    /// Whether the operator named `host` as a private host, the only ones reached in clear text.
    #[must_use]
    pub fn clear_text_allowed(&self, host: &str) -> bool {
        let host = host.strip_suffix('.').unwrap_or(host);
        self.rules
            .egress
            .allow_private_hosts
            .iter()
            .any(|named| named.eq_ignore_ascii_case(host))
    }

    /// Hands `mail` to `server`. `Ok` means that the server accepted it, not that it arrived; it is given at once, and
    /// the goodbye is said in a task of its own.
    ///
    /// # Errors
    /// [`Failure`]: the step that failed.
    pub async fn send(&self, server: &Server, mail: &Mail) -> Result<(), Failure> {
        if !server
            .problems(self.clear_text_allowed(&server.host))
            .is_empty()
        {
            return Err(Reason::Settings.into());
        }
        let given = AtomicBool::new(false);
        let exchange = self.exchange(server, mail, &given);
        let mut connection = tokio::time::timeout(self.deadline, exchange)
            .await
            .unwrap_or_else(|_| Err(Reason::Timeout.into()))
            .map_err(|failure| Failure {
                maybe_taken: given.load(Ordering::Relaxed) && failure.code.is_none(),
                ..failure
            })?;
        // Accepted: no caller waits for the goodbye, or its own time limit could call a sent mail a timeout.
        let goodbye = self.goodbye;
        tokio::spawn(async move {
            let _ = tokio::time::timeout(goodbye, connection.quit()).await;
        });
        Ok(())
    }

    /// The exchange up to the server's word that it has the message; sets `given` when it begins to give it.
    async fn exchange(
        &self,
        server: &Server,
        mail: &Mail,
        given: &AtomicBool,
    ) -> Result<AsyncSmtpConnection, Failure> {
        let (envelope, bytes) = compose(server, mail).map_err(|part| match part {
            Unwritable::Sender => Reason::SenderRefused,
            Unwritable::Recipient => Reason::RecipientRefused,
            Unwritable::Message => Reason::MessageRefused,
        })?;
        let (host, addr) = self
            .rules
            .check_host(&server.host, server.port, self.resolver.as_ref())
            .await
            .map_err(|error| match error {
                OutboundError::Unresolved { .. } => Reason::Unresolved,
                OutboundError::Refused { .. } => Reason::AddressRefused,
                _ => Reason::Settings,
            })?;
        // The operator's list says that a name may be private; when it has a public address, clear text would carry
        // a sign-in link over the Internet.
        if server.encryption == Encryption::None && classify(addr.ip()) == Class::Global {
            return Err(Reason::AddressRefused.into());
        }
        let tcp = self.dial.dial(addr).await.map_err(|_| Reason::Connect)?;
        // The message's last line is not held back until the rest is acknowledged.
        tcp.set_nodelay(true).map_err(|_| Reason::Connect)?;
        let hello = ClientId::Domain(
            envelope
                .from()
                .map_or("localhost", |from| from.domain())
                .to_owned(),
        );
        let mut connection = match server.encryption {
            Encryption::Tls => {
                let tls = self.tls(&host, tcp).await?;
                open(Box::new(tls), &hello).await?
            }
            Encryption::None => open(Box::new(tcp), &hello).await?,
            Encryption::Starttls => {
                let mut connection = open(Box::new(tcp), &hello).await?;
                let parameters = self.tls_parameters(host)?;
                connection
                    .starttls(parameters, &hello)
                    .await
                    .map_err(|error| Failure {
                        reason: Reason::Tls,
                        code: step(&error, Reason::Tls).code,
                        maybe_taken: false,
                    })?;
                connection
            }
        };
        if let Some((user, password)) = &server.login {
            let credentials = Credentials::new(user.clone(), password.expose().to_owned());
            let reply = connection
                .auth(&[Mechanism::Plain, Mechanism::Login], &credentials)
                .await;
            expect(reply, Severity::PositiveCompletion, Reason::SignIn)?;
        }
        let mut options = Vec::new();
        let ascii = |address: &lettre::Address| AsRef::<str>::as_ref(address).is_ascii();
        if !envelope.to().iter().chain(envelope.from()).all(ascii) {
            if !connection
                .server_info()
                .supports_feature(Extension::SmtpUtfEight)
            {
                return Err(Reason::RecipientRefused.into());
            }
            options.push(MailParameter::SmtpUtfEight);
        }
        let reply = connection
            .command(MailFrom::new(envelope.from().cloned(), options))
            .await;
        expect(reply, Severity::PositiveCompletion, Reason::SenderRefused)?;
        for to in envelope.to() {
            let reply = connection.command(Rcpt::new(to.clone(), Vec::new())).await;
            expect(
                reply,
                Severity::PositiveCompletion,
                Reason::RecipientRefused,
            )?;
        }
        let reply = connection.command(Data).await;
        expect(
            reply,
            Severity::PositiveIntermediate,
            Reason::MessageRefused,
        )?;
        given.store(true, Ordering::Relaxed);
        let reply = connection.message(&bytes).await;
        expect(reply, Severity::PositiveCompletion, Reason::MessageRefused)?;
        Ok(connection)
    }

    fn roots(&self) -> Result<RootCertStore, Failure> {
        match &self.trust {
            Trust::Public => Ok(webpki_roots()),
            Trust::Only(der) => {
                let mut roots = RootCertStore::empty();
                roots
                    .add(CertificateDer::from(der.clone()))
                    .map_err(|_| Reason::Tls)?;
                Ok(roots)
            }
        }
    }

    async fn tls(&self, host: &str, tcp: TcpStream) -> Result<Tls, Failure> {
        let config = tls_config_with_tls12(self.roots()?).map_err(|_| Reason::Tls)?;
        let name = ServerName::try_from(host.to_owned()).map_err(|_| Reason::Tls)?;
        let stream = TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await
            .map_err(|_| Reason::Tls)?;
        Ok(Tls(stream))
    }

    fn tls_parameters(&self, host: String) -> Result<TlsParameters, Failure> {
        let builder = TlsParameters::builder(host);
        let builder = match &self.trust {
            Trust::Public => builder.certificate_store(CertificateStore::WebpkiRoots),
            Trust::Only(der) => builder
                .certificate_store(CertificateStore::None)
                .add_root_certificate(Certificate::from_der(der.clone()).map_err(|_| Reason::Tls)?),
        };
        builder.build().map_err(|_| Reason::Tls.into())
    }
}

/// Reads the greeting and says hello.
async fn open(
    stream: Box<dyn AsyncTokioStream>,
    hello: &ClientId,
) -> Result<AsyncSmtpConnection, Failure> {
    AsyncSmtpConnection::connect_with_transport(stream, hello)
        .await
        .map_err(|error| step(&error, Reason::Protocol))
}

/// The failure of a step: `refused` when the server said no, else what went wrong with the exchange.
fn step(error: &Error, refused: Reason) -> Failure {
    let code = error.status().and_then(|c| c.to_string().parse().ok());
    let reason = if code.is_some() || error.is_client() {
        refused
    } else if error.is_response() {
        Reason::Protocol
    } else {
        Reason::Connect
    };
    Failure {
        reason,
        code,
        maybe_taken: false,
    }
}

/// `Ok` for a reply of the wanted class. A positive reply of another class answers some other command, so the
/// exchange is out of step and the message must not follow.
fn expect(
    reply: Result<Response, Error>,
    severity: Severity,
    refused: Reason,
) -> Result<(), Failure> {
    let reply = reply.map_err(|error| step(&error, refused))?;
    if reply.code().severity == severity {
        Ok(())
    } else {
        Err(Reason::Protocol.into())
    }
}

/// TLS from the first byte, as a stream the SMTP connection runs over.
struct Tls(TlsStream<TcpStream>);

impl fmt::Debug for Tls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Tls")
    }
}

impl AsyncTokioStream for Tls {
    fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.get_ref().0.peer_addr()
    }
}

impl AsyncRead for Tls {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Tls {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
