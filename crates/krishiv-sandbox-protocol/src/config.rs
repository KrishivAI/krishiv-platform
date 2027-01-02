// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! What an agent is started with: the backends write it, `krishiv-sandboxd run <file>` reads it once and deletes the
//! file.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::message::Sensitive;

/// The configuration of one sandbox's agent, as JSON in a file of mode 0600 that only the agent's user reads.
///
/// An unknown field is an error: a limit an older agent does not know must not be dropped in silence.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// [`AgentConfig::VERSION`] of the writer.
    pub version: u16,
    /// The sandbox (`sbx_...`).
    pub sandbox: String,
    /// The credential of the first control connection.
    pub bootstrap: Sensitive,
    /// Where the agent listens.
    pub endpoint: Endpoint,
    /// The identity directory. It exists, and the sandbox's user may write in it.
    pub identity_dir: PathBuf,
    /// The user code's home, and the folder it starts in.
    pub home: PathBuf,
    /// The file a task leaves its values in, for a sandbox that has one. The user code finds it in
    /// `KRISHIV_TASK_VALUES_FILE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values_file: Option<PathBuf>,
    /// Whom the user code runs as; as the agent's own user without one (`local-process`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<SandboxUser>,
    /// The sandbox's own command, started once the identity directory is there. Without one, only the data channel
    /// starts commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<SandboxCommand>,
    /// The whole environment of the user code. Never a secret: those are files of the identity directory.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The hard deadline, in milliseconds since 1970-01-01 UTC.
    pub deadline_ms: i64,
    /// What the user code may use of the machine.
    pub limits: SandboxLimits,
    /// The file helper's program.
    pub helper: PathBuf,
    /// The sandbox's cgroup (v2), where the agent can see one: it tells a kill for memory from another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<PathBuf>,
    /// The agent's standard input is the writing end of a pipe, and the agent sends one [`crate::EndRecord`] there when
    /// the command ends or the deadline passes.
    #[serde(default)]
    pub end_on_stdin: bool,
    /// The file the same record goes to instead, for a launcher that reads it once the agent is gone. It appears whole
    /// or not at all. Its folder exists, and the user code must not be able to open it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_file: Option<PathBuf>,
    /// The agent's first note on its standard error is [`start_note`] of this, before it starts anything. A launcher
    /// that reads the output from a log that drops its oldest part knows by it that nothing is missing in front. Nothing
    /// that runs in the sandbox may learn it beforehand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_mark: Option<String>,
}

/// The line, without its end, that an agent with [`AgentConfig::start_mark`] `mark` begins with.
#[must_use]
pub fn start_note(mark: &str) -> String {
    format!("krishiv-sandboxd: started {mark}")
}

/// Where an agent listens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Endpoint {
    /// A Unix socket, which the agent makes.
    Unix {
        /// Its path.
        path: PathBuf,
        /// The users that may connect, by the uid the kernel reports.
        peers: Vec<u32>,
    },
    /// A TCP port with TLS 1.3, where both sides show a certificate.
    ///
    /// The manager derived the agent's key itself, and it sends nothing to a listener that shows
    /// another one. The agent lets a caller in by the one URI name in the certificate it shows.
    Tls {
        /// The address and port. An address of all zeros goes with `toward` only.
        address: SocketAddr,
        /// For a launcher that cannot know the sandbox's address beforehand: a neighbour on the sandbox's network. The
        /// agent takes the address it would reach that neighbour from, so that it never listens on every address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        toward: Option<IpAddr>,
        /// The agent's own certificate, as PEM.
        certificate: String,
        /// Its private key, as PEM (PKCS#8).
        key: Sensitive,
        /// The certificates of the authorities that issue the callers' certificates, as PEM: more
        /// than one while a new one takes over from an old one.
        client_ca: String,
        /// The URI name of the callers that may use the control channel.
        control: String,
        /// The URI name of the callers that may use the data channel. Nobody may without one. The same name as
        /// `control` where the platform itself puts a task's files in: such a sandbox has no other caller, and that one
        /// shows the control credential there too.
        /// The agent does not know what the sandbox is for, so the backend refuses one name for both elsewhere.
        data: Option<String>,
        /// Whether a caller may connect from the agent's own address or a loopback one. User code in a sandbox can do
        /// only that, so a backend leaves it out; a test on one machine needs it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        local_callers: bool,
    },
}

/// The user the user code runs as. It gets no supplementary group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxUser {
    /// The uid; never 0.
    pub uid: u32,
    /// The gid; never 0.
    pub gid: u32,
}

/// The sandbox's own command.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxCommand {
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// Whether it is the work itself, such as a task: the sandbox is busy for as long as it runs. A server that waits
    /// for work is not, and then only the operations of the data channel and what the server reports make the sandbox
    /// busy.
    pub is_work: bool,
    /// The port of a server, on the sandbox's loopback address: the command finds it in `PORT`, and
    /// [`DataRequest::Connect`](crate::DataRequest::Connect) reaches it and no other. Only a command that is not the
    /// work itself has one, and it needs [`SandboxLimits::inet`].
    ///
    /// The server's standard input is then the writing end of a pipe, where it reports whether it is working: one byte
    /// at each change, [`SERVER_BUSY`](crate::SERVER_BUSY) or [`SERVER_IDLE`](crate::SERVER_IDLE). One that reports
    /// nothing is idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// What the user code may use of the machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxLimits {
    /// Whether it may open internet sockets. Where they go is the backend's network policy.
    pub inet: bool,
    /// The files and folders it may read and run, besides those it may write.
    pub read: Vec<PathBuf>,
    /// The files and folders it may write.
    pub write: Vec<PathBuf>,
    /// Whether these limits have to hold.
    pub landlock: Landlock,
}

/// How much of the file limits the kernel has to enforce.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Landlock {
    /// All of it, with the signal scope (Landlock ABI 6): user code does not start on an older kernel, or when a path
    /// of [`SandboxLimits`] cannot be opened. For a backend without a container around the sandbox.
    Required,
    /// What the kernel has.
    BestEffort,
}

/// Why a configuration cannot be used. It names the field, never a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// Written for another version.
    #[error("the configuration has another version than this agent")]
    Version,
    /// A path that has to be absolute is not.
    #[error("{0} is not an absolute path")]
    Relative(&'static str),
    /// The user code would run as root.
    #[error("the sandbox's user is root")]
    Root,
    /// A value that has to be there is empty.
    #[error("{0} is empty")]
    Empty(&'static str),
    /// A variable's name or value cannot be in an environment, or an argument holds a NUL.
    #[error("{0} holds a character it may not")]
    Character(&'static str),
    /// Two fields that exclude each other are both there.
    #[error("{0} and {1} exclude each other")]
    Both(&'static str, &'static str),
    /// A field is there without another one that it needs.
    #[error("{0} needs {1}")]
    Without(&'static str, &'static str),
    /// The agent would listen on every address, or has two ways to choose one.
    #[error("endpoint.address and endpoint.toward do not name one address together")]
    Address,
}

impl AgentConfig {
    /// The version of this layout. The agent and the backends ship together, so there is no reading of an older one.
    pub const VERSION: u16 = 1;

    /// Checks what the types do not say.
    ///
    /// # Errors
    /// The first field that cannot be used.
    pub fn check(&self) -> Result<(), ConfigError> {
        if self.version != Self::VERSION {
            return Err(ConfigError::Version);
        }
        if self.sandbox.is_empty() {
            return Err(ConfigError::Empty("sandbox"));
        }
        if self.bootstrap.expose().is_empty() {
            return Err(ConfigError::Empty("bootstrap"));
        }
        match &self.endpoint {
            Endpoint::Unix { path, peers } => {
                if peers.is_empty() {
                    return Err(ConfigError::Empty("endpoint.peers"));
                }
                absolute("endpoint.path", [path])?;
            }
            Endpoint::Tls {
                address,
                toward,
                certificate,
                key,
                client_ca,
                control,
                data,
                local_callers: _,
            } => {
                // A port the kernel chooses would be one that nobody knows.
                if address.port() == 0 {
                    return Err(ConfigError::Empty("endpoint.address"));
                }
                let open = address.ip().to_canonical().is_unspecified();
                // The neighbour has to be one address, of the family the agent is to listen in.
                let fits = toward.is_none_or(|t| {
                    !t.is_unspecified() && !t.is_multicast() && t.is_ipv4() == address.is_ipv4()
                });
                if open != toward.is_some() || !fits {
                    return Err(ConfigError::Address);
                }
                for (name, value) in [
                    ("endpoint.certificate", certificate.as_str()),
                    ("endpoint.key", key.expose()),
                    ("endpoint.client_ca", client_ca),
                    ("endpoint.control", control),
                ] {
                    if value.is_empty() {
                        return Err(ConfigError::Empty(name));
                    }
                }
                if data.as_deref() == Some("") {
                    return Err(ConfigError::Empty("endpoint.data"));
                }
            }
        }
        absolute("identity_dir", [&self.identity_dir])?;
        absolute("home", [&self.home])?;
        absolute("values_file", &self.values_file)?;
        absolute("limits.read", &self.limits.read)?;
        absolute("limits.write", &self.limits.write)?;
        absolute("helper", [&self.helper])?;
        absolute("cgroup", &self.cgroup)?;
        absolute("end_file", &self.end_file)?;
        if let Some(mark) = &self.start_mark {
            if mark.is_empty() {
                return Err(ConfigError::Empty("start_mark"));
            }
            if !mark.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                return Err(ConfigError::Character("start_mark"));
            }
        }
        if self.end_on_stdin && self.end_file.is_some() {
            return Err(ConfigError::Both("end_on_stdin", "end_file"));
        }
        if self.user.is_some_and(|u| u.uid == 0 || u.gid == 0) {
            return Err(ConfigError::Root);
        }
        if let Some(command) = &self.command {
            check_argv("command.argv", &command.argv)?;
            if command.port == Some(0) {
                return Err(ConfigError::Empty("command.port"));
            }
            if command.is_work && command.port.is_some() {
                return Err(ConfigError::Both("command.is_work", "command.port"));
            }
            // It could not listen at all.
            if command.port.is_some() && !self.limits.inet {
                return Err(ConfigError::Without("command.port", "limits.inet"));
            }
        }
        check_env("env", &self.env)
    }
}

fn absolute<'a, P: AsRef<Path> + 'a>(
    field: &'static str,
    paths: impl IntoIterator<Item = &'a P>,
) -> Result<(), ConfigError> {
    if paths.into_iter().all(|p| p.as_ref().is_absolute()) {
        Ok(())
    } else {
        Err(ConfigError::Relative(field))
    }
}

/// Checks a command: a program, and no NUL in any argument.
///
/// # Errors
/// [`ConfigError::Empty`] or [`ConfigError::Character`], with `field` as the name.
pub fn check_argv(field: &'static str, argv: &[String]) -> Result<(), ConfigError> {
    if argv.first().is_none_or(String::is_empty) {
        return Err(ConfigError::Empty(field));
    }
    if argv.iter().any(|a| a.contains('\0')) {
        return Err(ConfigError::Character(field));
    }
    Ok(())
}

/// Checks variables: no empty name, no `=` in a name, no NUL.
///
/// # Errors
/// [`ConfigError::Character`], with `field` as the name.
pub fn check_env(field: &'static str, env: &BTreeMap<String, String>) -> Result<(), ConfigError> {
    let bad =
        |(k, v): (&String, &String)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0');
    if env.iter().any(bad) {
        return Err(ConfigError::Character(field));
    }
    Ok(())
}

impl fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The command's arguments and the variables' values are the customer's.
        f.debug_struct("AgentConfig")
            .field("version", &self.version)
            .field("sandbox", &self.sandbox)
            .field("endpoint", &self.endpoint)
            .field("user", &self.user)
            .field("command", &self.command)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("deadline_ms", &self.deadline_ms)
            .field("limits", &self.limits)
            .field("end_on_stdin", &self.end_on_stdin)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for SandboxCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxCommand")
            .field("arguments", &self.argv.len())
            .field("is_work", &self.is_work)
            .field("port", &self.port)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use super::*;

    fn config() -> AgentConfig {
        AgentConfig {
            version: AgentConfig::VERSION,
            sandbox: "sbx_1".into(),
            bootstrap: Sensitive::new("boot-secret"),
            endpoint: Endpoint::Unix {
                path: "/run/s.sock".into(),
                peers: vec![1000],
            },
            identity_dir: "/run/identity".into(),
            home: "/work".into(),
            values_file: None,
            user: Some(SandboxUser {
                uid: 10001,
                gid: 10001,
            }),
            command: Some(SandboxCommand {
                argv: vec!["python3".into(), "secret-arg".into()],
                is_work: true,
                port: None,
            }),
            env: BTreeMap::from([("A".into(), "secret-value".into())]),
            deadline_ms: 1,
            limits: SandboxLimits {
                inet: false,
                read: vec!["/usr".into()],
                write: vec!["/work".into()],
                landlock: Landlock::Required,
            },
            helper: "/krishiv/krishiv-sandbox-files".into(),
            cgroup: None,
            end_on_stdin: false,
            end_file: None,
            start_mark: Some("secretmark".into()),
        }
    }

    fn over_tls() -> Endpoint {
        Endpoint::Tls {
            address: "10.0.0.2:7443".parse().unwrap(),
            toward: None,
            certificate: "certificate".into(),
            key: Sensitive::new("secret-key"),
            client_ca: "authority".into(),
            control: "spiffe://i/platformd/a".into(),
            data: Some("spiffe://i/platformd/b".into()),
            local_callers: false,
        }
    }

    #[test]
    fn it_reads_back_and_prints_no_content() {
        for endpoint in [config().endpoint, over_tls()] {
            let c = AgentConfig {
                endpoint,
                ..config()
            };
            assert_eq!(c.check(), Ok(()));
            let json = serde_json::to_string(&c).unwrap();
            assert_eq!(serde_json::from_str::<AgentConfig>(&json).unwrap(), c);
            assert!(!format!("{c:?}").contains("secret"), "{c:?}");
        }
    }

    #[test]
    fn a_tls_endpoint_needs_every_part() {
        for part in ["certificate", "key", "client_ca", "control", "data"] {
            let mut v = serde_json::to_value(over_tls()).unwrap();
            v["tls"][part] = "".into();
            let mut c = config();
            c.endpoint = serde_json::from_value(v).unwrap();
            let name = format!("endpoint.{part}");
            assert!(
                matches!(c.check(), Err(ConfigError::Empty(empty)) if empty == name),
                "{part}"
            );
        }
        let mut v = serde_json::to_value(over_tls()).unwrap();
        v["tls"]["address"] = "10.0.0.2:0".into();
        let mut c = config();
        c.endpoint = serde_json::from_value(v).unwrap();
        assert_eq!(c.check(), Err(ConfigError::Empty("endpoint.address")));
    }

    #[test]
    fn it_listens_on_one_address_only() {
        let check = |address: &str, toward: Option<&str>| {
            let mut v = serde_json::to_value(over_tls()).unwrap();
            v["tls"]["address"] = address.into();
            if let Some(toward) = toward {
                v["tls"]["toward"] = toward.into();
            }
            let mut c = config();
            c.endpoint = serde_json::from_value(v).unwrap();
            c.check()
        };
        assert_eq!(check("10.0.0.2:7443", None), Ok(()));
        assert_eq!(check("0.0.0.0:7443", Some("10.0.0.1")), Ok(()));
        assert_eq!(check("[::]:7443", Some("fd00::1")), Ok(()));
        for (address, toward) in [
            ("0.0.0.0:7443", None),
            ("[::]:7443", None),
            ("[::ffff:0.0.0.0]:7443", None),
            ("10.0.0.2:7443", Some("10.0.0.1")),
            ("0.0.0.0:7443", Some("0.0.0.0")),
            ("0.0.0.0:7443", Some("224.0.0.1")),
            ("0.0.0.0:7443", Some("fd00::1")),
        ] {
            assert_eq!(
                check(address, toward),
                Err(ConfigError::Address),
                "{address} {toward:?}"
            );
        }
    }

    #[test]
    fn one_name_can_have_both_channels() {
        let mut v = serde_json::to_value(over_tls()).unwrap();
        v["tls"]["data"] = v["tls"]["control"].clone();
        let mut c = config();
        c.endpoint = serde_json::from_value(v).unwrap();
        assert_eq!(c.check(), Ok(()));
    }

    #[test]
    fn local_callers_are_out_unless_the_configuration_says_so() {
        let v = serde_json::to_value(over_tls()).unwrap();
        assert_eq!(v["tls"].get("local_callers"), None);
        let back: Endpoint = serde_json::from_value(v).unwrap();
        assert_eq!(back, over_tls());
    }

    #[test]
    fn an_unknown_field_is_an_error() {
        let mut v = serde_json::to_value(config()).unwrap();
        v["limits"]["new_limit"] = true.into();
        assert!(serde_json::from_value::<AgentConfig>(v).is_err());
    }

    #[test]
    fn it_refuses_what_it_cannot_hold_to() {
        let check = |change: fn(&mut AgentConfig)| {
            let mut c = config();
            change(&mut c);
            c.check().unwrap_err()
        };
        assert_eq!(check(|c| c.version = 2), ConfigError::Version);
        assert_eq!(
            check(|c| c.home = "work".into()),
            ConfigError::Relative("home")
        );
        assert_eq!(
            check(|c| c.limits.write.push("x".into())),
            ConfigError::Relative("limits.write")
        );
        assert_eq!(
            check(|c| c.user = Some(SandboxUser { uid: 0, gid: 1 })),
            ConfigError::Root
        );
        assert_eq!(
            check(|c| c.bootstrap = Sensitive::new("")),
            ConfigError::Empty("bootstrap")
        );
        assert_eq!(
            check(|c| c.command = Some(SandboxCommand {
                argv: vec![],
                is_work: false,
                port: None,
            })),
            ConfigError::Empty("command.argv")
        );
        let server = |is_work, port| {
            Some(SandboxCommand {
                argv: vec!["server".into()],
                is_work,
                port: Some(port),
            })
        };
        let mut c = config();
        c.command = server(false, 8000);
        assert_eq!(
            c.check(),
            Err(ConfigError::Without("command.port", "limits.inet"))
        );
        c.limits.inet = true;
        assert_eq!(c.check(), Ok(()));
        c.command = server(false, 0);
        assert_eq!(c.check(), Err(ConfigError::Empty("command.port")));
        c.command = server(true, 8000);
        assert_eq!(
            c.check(),
            Err(ConfigError::Both("command.is_work", "command.port"))
        );
        assert_eq!(
            check(|c| c.end_file = Some("end".into())),
            ConfigError::Relative("end_file")
        );
        assert_eq!(
            check(|c| {
                c.end_on_stdin = true;
                c.end_file = Some("/run/end".into());
            }),
            ConfigError::Both("end_on_stdin", "end_file")
        );
        assert_eq!(
            check(|c| c.start_mark = Some(String::new())),
            ConfigError::Empty("start_mark")
        );
        assert_eq!(
            check(|c| c.start_mark = Some("a\nb".into())),
            ConfigError::Character("start_mark")
        );
        assert_eq!(
            check(|c| drop(c.env.insert("A=B".into(), String::new()))),
            ConfigError::Character("env")
        );
    }
}
