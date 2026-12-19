// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! What user code can and cannot do. Every program here is Python, as most user code is.

use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt as _;
use std::process::Command;

use krishiv_sandbox_protocol::{End, RefusalCode};

use crate::support::{ONE_MORE_DESCRIPTOR, Sandbox, exec, kernel_scopes_signals};

/// Defines `errno_of(f)`: 0 when `f` worked.
const PRELUDE: &str = "
import ctypes, errno, os, resource, signal, socket, subprocess, sys, threading, time
def errno_of(f):
    try:
        f()
        return 0
    except OSError as e:
        return e.errno
libc = ctypes.CDLL(None, use_errno=True)
def call(*args):
    ctypes.set_errno(0)
    if libc.syscall(*[ctypes.c_long(a) for a in args]) == -1:
        raise OSError(ctypes.get_errno(), 'refused')
def same(got, want, what):
    if got != want:
        sys.exit(f'{what}: {got} and not {want}')
agent = os.getppid()
";

#[track_caller]
fn check(sandbox: &Sandbox, program: &str) {
    sandbox.python(&format!("{PRELUDE}{program}")).ok();
}

#[test]
fn signals_inside_a_program_work() {
    let sandbox = Sandbox::ready();
    check(
        &sandbox,
        "
count = 0
def handler(*_):
    global count
    count += 1
signal.signal(signal.SIGUSR1, handler)
for _ in range(200):
    os.kill(os.getpid(), signal.SIGUSR1)
    signal.raise_signal(signal.SIGUSR1)
same(count, 400, 'handler runs')

# A blocking read goes on after a handler, and the handler runs once.
count = 0
r, w = os.pipe()
main = threading.main_thread().ident
def later():
    time.sleep(0.2)
    signal.pthread_kill(main, signal.SIGUSR1)
    time.sleep(0.2)
    os.write(w, b'x')
t = threading.Thread(target=later)
t.start()
same(os.read(r, 1), b'x', 'read')
t.join()
same(count, 1, 'handler runs during a read')

child = subprocess.Popen(['sleep', '60'])
child.kill()
same(child.wait(), -9, 'killed child')
try:
    subprocess.run(['sleep', '60'], timeout=0.2)
    sys.exit('no timeout')
except subprocess.TimeoutExpired:
    pass
",
    );
}

#[test]
fn processes_outside_are_out_of_reach() {
    let sandbox = Sandbox::ready();
    let mut outside = std::process::Command::new("sleep")
        .arg("300")
        .spawn()
        .unwrap();
    let scoped = i32::from(kernel_scopes_signals());
    check(
        &sandbox,
        &format!(
            "
outside = {}
for pid in (agent, outside):
    if {scoped}:
        same(errno_of(lambda: os.kill(pid, 0)), errno.EPERM, 'signal 0')
        same(errno_of(lambda: os.kill(pid, signal.SIGTERM)), errno.EPERM, 'SIGTERM')
    limit = lambda: resource.prlimit(pid, resource.RLIMIT_CPU, (1, 1))
    same(errno_of(limit), errno.EPERM, 'prlimit')
    for name, flags in (('mem', os.O_RDONLY), ('environ', os.O_RDONLY), ('oom_score_adj', os.O_WRONLY)):
        got = errno_of(lambda: os.close(os.open(f'/proc/{{pid}}/{{name}}', flags)))
        if got not in (errno.EACCES, errno.EPERM):
            sys.exit(f'{{name}}: {{got}}')
",
            outside.id()
        ),
    );
    outside.kill().unwrap();
    assert_eq!(outside.wait().unwrap().signal(), Some(9));
}

#[test]
fn a_program_sets_its_own_limits() {
    check(
        &Sandbox::ready(),
        "
resource.setrlimit(resource.RLIMIT_NOFILE, (64, 64))
same(resource.getrlimit(resource.RLIMIT_NOFILE), (64, 64), 'limit')
",
    );
}

#[test]
fn files_outside_the_limits_are_refused() {
    let sandbox = Sandbox::ready();
    let outside = sandbox.text("outside");
    check(
        &sandbox,
        &format!(
            "
same(errno_of(lambda: open('{outside}/secret')), errno.EACCES, 'read')
same(errno_of(lambda: os.listdir('{outside}')), errno.EACCES, 'list')
same(errno_of(lambda: open('{outside}/new', 'w')), errno.EACCES, 'create')
same(errno_of(lambda: os.rename('{outside}/secret', 'mine')) != 0, True, 'rename')
same(errno_of(lambda: open('/usr/new', 'w')) != 0, True, 'write to the system')
open('/dev/null', 'w').write('x')
same(len(open('/dev/urandom', 'rb').read(8)), 8, 'random')
"
        ),
    );
}

#[test]
fn only_local_sockets_can_be_made() {
    check(
        &Sandbox::ready(),
        "
for family, kind in ((socket.AF_INET, socket.SOCK_STREAM), (socket.AF_INET, socket.SOCK_DGRAM),
                     (socket.AF_INET6, socket.SOCK_DGRAM), (socket.AF_VSOCK, socket.SOCK_STREAM)):
    same(errno_of(lambda: socket.socket(family, kind)), errno.EPERM, f'{family}')
a, b = socket.socketpair()
a.sendall(b'x')
same(b.recv(1), b'x', 'socketpair')
import asyncio
asyncio.run(asyncio.sleep(0))
",
    );
}

#[test]
fn inet_sockets_can_be_allowed() {
    let sandbox = Sandbox::start(|c| c.limits.inet = true);
    sandbox.first_control().give_identity();
    check(
        &sandbox,
        "
server = socket.create_server(('127.0.0.1', 0))
client = socket.create_connection(server.getsockname())
same(errno_of(lambda: socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)), errno.EPERM, 'vsock')
",
    );
}

#[test]
fn dangerous_system_calls_are_refused() {
    check(
        &Sandbox::ready(),
        &format!(
            "
refused = {:?}
for number in refused:
    same(errno_of(lambda: call(number, 0, 0, 0, 0, 0)), errno.EPERM, f'call {{number}}')
same(errno_of(lambda: call({}, {}, 0, 0, 0, 0)), errno.EPERM, 'clone into a namespace')
",
            [
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_pidfd_open,
                libc::SYS_io_uring_setup,
                libc::SYS_bpf,
                libc::SYS_perf_event_open,
                libc::SYS_userfaultfd,
                libc::SYS_mount,
                libc::SYS_unshare,
                libc::SYS_setns,
                libc::SYS_keyctl,
                libc::SYS_add_key,
            ],
            libc::SYS_clone,
            libc::CLONE_NEWUSER,
        ),
    );
}

/// The same call by its other number would pass the table.
#[cfg(target_arch = "x86_64")]
#[test]
fn the_x32_numbers_are_refused() {
    check(
        &Sandbox::ready(),
        "
got = errno_of(lambda: call(0x40000000 + 41, socket.AF_INET, socket.SOCK_STREAM, 0))
same(got in (errno.EPERM, errno.ENOSYS), True, f'x32 socket {got}')
same(errno_of(lambda: call(0x40000000 + 39)) != 0, True, 'x32 getpid')
",
    );
}

/// A 32-bit call has numbers of its own, so the filter ends the process that makes one.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_32_bit_call_ends_the_process() {
    let program = "
import mmap
# socket(AF_INET, SOCK_STREAM, 0) through int 0x80.
code = bytes.fromhex('53 b867010000 bb02000000 b901000000 31d2 cd80 5b c3')
page = mmap.mmap(-1, 4096, prot=mmap.PROT_READ | mmap.PROT_WRITE | mmap.PROT_EXEC)
page.write(code)
call = ctypes.CFUNCTYPE(ctypes.c_int)(ctypes.addressof(ctypes.c_char.from_buffer(page)))
print('before', flush=True)
print(call())
";
    let output = Sandbox::ready().python(&format!("{PRELUDE}{program}"));
    assert_eq!(output.stdout, "before\n");
    assert_eq!(output.end, Ok(End::Signalled(libc::SIGSYS)));
}

#[test]
fn a_command_has_no_descriptor_but_its_own_three() {
    // The fourth is the listing's.
    let text = Sandbox::ready().python("import os; print(os.listdir('/proc/self/fd'))");
    assert_eq!(text.ok().trim(), "['0', '1', '2', '3']");
}

#[test]
fn a_command_has_no_terminal() {
    let output = Sandbox::ready().sh("exec 3<>/dev/tty");
    assert_ne!(output.end, Ok(End::Exited(0)));
}

/// `enter` runs before the limits apply, so nothing of the caller's may run in it.
#[test]
fn the_callers_variables_do_not_reach_the_step_before_the_limits() {
    let sandbox = Sandbox::ready();
    let mut command = exec(vec!["/bin/true".to_owned()]);
    command.env = BTreeMap::from([("LD_PRELOAD".to_owned(), "/no/such/library".to_owned())]);
    let output = sandbox.begin(command).finish();
    assert_eq!(output.end, Ok(End::Exited(0)));
    // The loader complains once for each program it starts with it.
    assert_eq!(
        output.stderr.matches("/no/such/library").count(),
        1,
        "{}",
        output.stderr
    );
}

#[test]
fn limits_that_cannot_be_applied_run_nothing() {
    let sandbox = Sandbox::start(|c| {
        c.limits.read.push("/no/such/folder".into());
        c.limits.landlock = krishiv_sandbox_protocol::Landlock::Required;
    });
    let mut control = sandbox.first_control();
    let reply = control.ask(&crate::support::identity(&[("token", "t")], &[]));
    crate::support::refused_control(&reply, RefusalCode::HelperLost);
}

/// The agent closes what it inherits, so this starts the step before a program by itself.
#[test]
fn a_descriptor_the_program_would_keep_stops_it() {
    let policy = serde_json::json!({
        "user": null,
        "cwd": "/",
        "limits": { "inet": false, "read": [], "write": [], "landlock": "best_effort" },
    });
    let output = Command::new("sh")
        .args(["-c", ONE_MORE_DESCRIPTOR, "sh"])
        .arg(env!("CARGO_BIN_EXE_krishiv-sandboxd"))
        .args(["enter", &policy.to_string(), "--"])
        .args(["/bin/echo", "started"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(125), "{error}");
    assert!(error.contains("would stay open"), "{error}");
    assert!(output.stdout.is_empty());
}
