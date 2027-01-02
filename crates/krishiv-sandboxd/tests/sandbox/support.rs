// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! One agent and the two kinds of connection to it.

use std::collections::BTreeMap;
use std::io::{PipeReader, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use krishiv_sandbox_protocol::{
    AgentConfig, Bytes, ChannelFrame, ControlReply, ControlRequest, Credential, DataReply,
    DataRequest, End, Endpoint, Exec, IdentityFile, Landlock, Open, OpenData, PutFile, PutIdentity,
    Refusal, RefusalCode, SandboxCommand, SandboxLimits, Sensitive, Status, UserState, VERSION,
    decode, encode,
};
use tempfile::TempDir;

pub(crate) const NAME: &str = "sbx_test";
const BOOTSTRAP: &str = "bootstrap-credential";
pub(crate) const CONTROL: &str = "control-credential";
pub(crate) const PATIENCE: Duration = Duration::from_secs(30);
/// Leaves a descriptor open for the program of its arguments, as some supervisors and CI runners do.
pub(crate) const ONE_MORE_DESCRIPTOR: &str = r#"exec 9</dev/null; exec "$@""#;

pub(crate) fn now_ms() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(now.as_millis()).unwrap()
}

/// Whether the kernel can keep signals inside a sandbox (Landlock ABI 6, Linux 6.12).
pub(crate) fn kernel_scopes_signals() -> bool {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    let mut parts = release.split(['.', '-']).map(|p| p.trim().parse::<u32>());
    let version = (
        parts.next().unwrap().unwrap(),
        parts.next().unwrap().unwrap(),
    );
    let scopes = version >= (6, 12);
    if !scopes {
        eprintln!("Linux {release} cannot scope signals: those cases are not checked");
    }
    scopes
}

/// Waits until `what` answers.
pub(crate) fn until<T>(what: impl FnMut() -> Option<T>) -> T {
    within(PATIENCE, what)
}

/// Waits until `what` answers, at most this long.
fn within<T>(limit: Duration, mut what: impl FnMut() -> Option<T>) -> T {
    let begun = Instant::now();
    loop {
        if let Some(value) = what() {
            return value;
        }
        assert!(begun.elapsed() < limit, "it did not happen in time");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What a connection runs over.
pub(crate) trait Stream: std::io::Read + std::io::Write {}

impl<T: std::io::Read + std::io::Write> Stream for T {}

pub(crate) struct Connection {
    stream: Box<dyn Stream>,
    read: Vec<u8>,
}

impl Connection {
    pub(crate) fn over(stream: impl Stream + 'static) -> Self {
        Self {
            stream: Box::new(stream),
            read: Vec::new(),
        }
    }

    pub(crate) fn send<F: ChannelFrame>(&mut self, frame: &F) {
        self.stream.write_all(&encode(frame).unwrap()).unwrap();
        self.stream.flush().unwrap();
    }

    /// Sends a file's frames, and answers what the agent says. One that refuses the file does so before it has all of
    /// it and closes, so a write can fail while the refusal is there to read.
    pub(crate) fn put(&mut self, file: PutFile, pieces: &[&[u8]]) -> Option<DataReply> {
        let pieces = pieces
            .iter()
            .map(|piece| DataRequest::Chunk(Bytes(piece.to_vec())));
        let frames = std::iter::once(DataRequest::Put(file))
            .chain(pieces)
            .chain([DataRequest::End]);
        for frame in frames {
            let sent = self.stream.write_all(&encode(&frame).unwrap());
            match sent.and_then(|()| self.stream.flush()) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    break;
                }
                Err(e) => panic!("not sent: {e}"),
            }
        }
        self.next()
    }

    /// The next frame; `None` when the agent closed the connection.
    pub(crate) fn next<F: ChannelFrame>(&mut self) -> Option<F> {
        loop {
            if let Some((frame, size)) = decode(&self.read).unwrap() {
                self.read.drain(..size);
                return Some(frame);
            }
            let mut piece = [0; 8192];
            match self.stream.read(&mut piece) {
                Ok(0) => return None,
                Ok(n) => self.read.extend(piece.iter().take(n)),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => return None,
                Err(e) => panic!("no answer: {e}"),
            }
        }
    }

    pub(crate) fn ask(&mut self, request: &ControlRequest) -> ControlReply {
        self.send(request);
        self.next().unwrap()
    }

    pub(crate) fn status(&mut self) -> Status {
        match self.ask(&ControlRequest::Status) {
            ControlReply::Status(status) => status,
            other => panic!("{other:?}"),
        }
    }

    pub(crate) fn wait_end(&mut self) -> End {
        until(|| {
            let status = self.status();
            (status.state == UserState::Ended).then(|| status.end.unwrap())
        })
    }

    /// Reads a command's output to its end.
    pub(crate) fn finish(&mut self) -> Output {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let end = loop {
            match self.next::<DataReply>() {
                Some(DataReply::Stdout(Bytes(b))) => stdout.extend(b),
                Some(DataReply::Stderr(Bytes(b))) => stderr.extend(b),
                Some(DataReply::Exited(end)) => break Ok(end),
                Some(DataReply::Refused(refusal)) => break Err(refusal.code),
                other => panic!("{other:?}"),
            }
        };
        Output {
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            end,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Output {
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) end: Result<End, RefusalCode>,
}

impl Output {
    /// The output of a command that must have succeeded.
    #[track_caller]
    pub(crate) fn ok(self) -> String {
        assert_eq!(self.end, Ok(End::Exited(0)), "{self:?}");
        self.stdout
    }
}

pub(crate) struct Sandbox {
    dir: TempDir,
    agent: Child,
}

impl Sandbox {
    /// An agent without a command of its own, with its identity: ready for commands.
    pub(crate) fn ready() -> Self {
        let sandbox = Self::start(|_| {});
        sandbox.first_control().give_identity();
        sandbox
    }

    /// An agent with a shell command of its own, with its identity.
    pub(crate) fn with_command(script: &str) -> (Self, Connection) {
        let sandbox = Self::start(|c| {
            c.command = Some(SandboxCommand {
                argv: sh(script),
                is_work: true,
            });
        });
        let mut control = sandbox.first_control();
        control.give_identity();
        (sandbox, control)
    }

    /// An agent that waits for its first connection.
    pub(crate) fn start(change: impl FnOnce(&mut AgentConfig)) -> Self {
        Self::start_with(Stdio::null(), Stdio::inherit(), change)
    }

    /// An agent that runs `script` and records its end on the pipe.
    pub(crate) fn with_record(script: &str) -> (Self, Connection, PipeReader) {
        let (reading, writing) = std::io::pipe().unwrap();
        let sandbox = Self::start_with(writing.into(), Stdio::inherit(), |c| {
            c.end_on_stdin = true;
            c.command = Some(SandboxCommand {
                argv: sh(script),
                is_work: true,
            });
        });
        let mut control = sandbox.first_control();
        control.give_identity();
        (sandbox, control, reading)
    }

    /// An agent with this standard input, and the standard error that its command gets too.
    pub(crate) fn start_with(
        stdin: Stdio,
        stderr: Stdio,
        change: impl FnOnce(&mut AgentConfig),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for folder in ["home", "identity", "outside"] {
            std::fs::create_dir(at(folder)).unwrap();
        }
        std::fs::write(at("outside/secret"), "not for user code").unwrap();
        let system = ["/usr", "/lib", "/lib64", "/bin", "/etc", "/proc"];
        let mut config = AgentConfig {
            version: AgentConfig::VERSION,
            sandbox: NAME.to_owned(),
            bootstrap: Sensitive::new(BOOTSTRAP),
            endpoint: Endpoint::Unix {
                path: at("agent.sock"),
                peers: vec![rustix::process::getuid().as_raw()],
            },
            identity_dir: at("identity"),
            home: at("home"),
            values_file: Some(at("home/values")),
            user: None,
            command: None,
            env: BTreeMap::from([("FROM_CONFIG".to_owned(), "yes".to_owned())]),
            deadline_ms: now_ms() + 120_000,
            limits: SandboxLimits {
                inet: false,
                read: system
                    .iter()
                    .map(PathBuf::from)
                    .filter(|p| p.exists())
                    .collect(),
                write: vec![at("home")],
                landlock: if kernel_scopes_signals() {
                    Landlock::Required
                } else {
                    Landlock::BestEffort
                },
            },
            helper: PathBuf::from(env!("CARGO_BIN_EXE_krishiv-sandbox-files")),
            cgroup: None,
            end_on_stdin: false,
            end_file: None,
            start_mark: None,
        };
        change(&mut config);
        std::fs::write(at("agent.json"), serde_json::to_vec(&config).unwrap()).unwrap();
        let agent = Command::new("sh")
            .args(["-c", ONE_MORE_DESCRIPTOR, "sh"])
            .arg(env!("CARGO_BIN_EXE_krishiv-sandboxd"))
            .arg("run")
            .arg(at("agent.json"))
            .env("FROM_AGENT", "a variable of the agent")
            .stdin(stdin)
            .stderr(stderr)
            .spawn()
            .unwrap();
        Self { dir, agent }
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) fn text(&self, name: &str) -> String {
        self.path(name).to_str().unwrap().to_owned()
    }

    pub(crate) fn pid(&self) -> u32 {
        self.agent.id()
    }

    pub(crate) fn connect(&self) -> Connection {
        let socket = self.path("agent.sock");
        let stream = until(|| UnixStream::connect(&socket).ok());
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        Connection::over(stream)
    }

    pub(crate) fn open_control(&self, credential: Credential) -> (Connection, ControlReply) {
        let mut connection = self.connect();
        let reply = connection.open_control(credential);
        (connection, reply)
    }

    #[track_caller]
    fn opened((connection, reply): (Connection, ControlReply)) -> Connection {
        assert!(matches!(reply, ControlReply::Opened(_)), "{reply:?}");
        connection
    }

    /// The first control connection, with the bootstrap credential.
    pub(crate) fn first_control(&self) -> Connection {
        Self::opened(self.open_control(bootstrap()))
    }

    /// A later control connection.
    pub(crate) fn control(&self) -> Connection {
        Self::opened(self.open_control(control()))
    }

    /// An open data connection.
    pub(crate) fn data(&self) -> Connection {
        let mut connection = self.connect();
        let reply = connection.open_data();
        assert!(matches!(reply, DataReply::Opened(_)), "{reply:?}");
        connection
    }

    pub(crate) fn begin(&self, exec: Exec) -> Connection {
        let mut connection = self.data();
        connection.send(&DataRequest::Exec(exec));
        connection
    }

    pub(crate) fn sh(&self, script: &str) -> Output {
        self.begin(exec(sh(script))).finish()
    }

    pub(crate) fn python(&self, program: &str) -> Output {
        self.begin(exec(python(program))).finish()
    }

    /// Waits for the agent's own end.
    pub(crate) fn exit(&mut self) -> ExitStatus {
        self.exit_within(PATIENCE)
    }

    pub(crate) fn exit_within(&mut self, limit: Duration) -> ExitStatus {
        within(limit, || self.agent.try_wait().unwrap())
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // It ends what it started itself; killed, it could not.
        if matches!(self.agent.try_wait(), Ok(None)) {
            if let Some(pid) = i32::try_from(self.pid())
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            }
            let _ = self.agent.wait();
        }
    }
}

impl Connection {
    pub(crate) fn open_control(&mut self, credential: Credential) -> ControlReply {
        self.ask(&ControlRequest::Open(Open {
            version: VERSION,
            sandbox: NAME.to_owned(),
            credential,
        }))
    }

    pub(crate) fn open_data(&mut self) -> DataReply {
        self.open_data_with(None)
    }

    pub(crate) fn open_data_with(&mut self, control: Option<&str>) -> DataReply {
        self.send(&DataRequest::Open(OpenData {
            version: VERSION,
            sandbox: NAME.to_owned(),
            control: control.map(Sensitive::new),
        }));
        self.next().unwrap()
    }

    pub(crate) fn give_identity(&mut self) {
        let reply = self.ask(&identity(&[("token", "the-first-token")], &[]));
        assert_eq!(reply, ControlReply::Done);
    }
}

pub(crate) fn bootstrap() -> Credential {
    Credential::Bootstrap {
        bootstrap: Sensitive::new(BOOTSTRAP),
        control: Sensitive::new(CONTROL),
    }
}

pub(crate) fn control() -> Credential {
    Credential::Control(Sensitive::new(CONTROL))
}

pub(crate) fn identity(files: &[(&str, &str)], remove: &[&str]) -> ControlRequest {
    ControlRequest::PutIdentity(PutIdentity {
        files: files
            .iter()
            .map(|(name, content)| IdentityFile {
                name: name.parse().unwrap(),
                content: Sensitive::new(*content),
            })
            .collect(),
        remove: remove.iter().map(|n| n.parse().unwrap()).collect(),
    })
}

pub(crate) fn exec(argv: Vec<String>) -> Exec {
    Exec {
        argv,
        env: BTreeMap::new(),
        cwd: None,
        timeout_ms: Some(60_000),
    }
}

pub(crate) fn sh(script: &str) -> Vec<String> {
    ["sh", "-c", script].map(str::to_owned).to_vec()
}

pub(crate) fn python(program: &str) -> Vec<String> {
    ["python3", "-c", program].map(str::to_owned).to_vec()
}

#[track_caller]
pub(crate) fn refused(reply: Option<DataReply>, code: RefusalCode) {
    match reply {
        Some(DataReply::Refused(Refusal { code: got, .. })) => assert_eq!(got, code),
        other => panic!("{other:?}"),
    }
}

#[track_caller]
pub(crate) fn refused_control(reply: &ControlReply, code: RefusalCode) {
    match reply {
        ControlReply::Refused(refusal) => assert_eq!(refusal.code, code),
        other => panic!("{other:?}"),
    }
}

/// The processes that have `mark` on their command line.
pub(crate) fn marked(mark: &str) -> Vec<u32> {
    let pids = std::fs::read_dir("/proc").unwrap().flatten();
    let pids = pids.filter_map(|e| e.file_name().to_str()?.parse().ok());
    pids.filter(|pid| {
        let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        line.split(|b| *b == 0).any(|arg| arg == mark.as_bytes())
    })
    .collect()
}

pub(crate) fn runs(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}
