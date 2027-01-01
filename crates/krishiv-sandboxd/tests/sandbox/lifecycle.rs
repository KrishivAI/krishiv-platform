// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Start, stop, the deadline, and what is known after the end.

use std::io::{PipeReader, Read as _};
use std::process::Stdio;
use std::time::{Duration, Instant};

use krishiv_sandbox_protocol::{
    Bytes, ControlReply, ControlRequest, DataReply, DataRequest, End, EndRecord, GetFile, PutFile,
    RefusalCode, SandboxCommand, SetDeadline, Stop, UserState, start_note,
};

use crate::support::{
    CONTROL, Connection, Sandbox, exec, identity, marked, now_ms, python, refused_control, runs,
    sh, until,
};

fn stop(grace_ms: u32) -> ControlRequest {
    ControlRequest::Stop(Stop { grace_ms })
}

/// The state that the answer to a stop has.
fn stopped(reply: ControlReply) -> UserState {
    match reply {
        ControlReply::Status(status) => status.state,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_configuration_is_deleted_before_user_code_runs() {
    let sandbox = Sandbox::ready();
    assert!(!sandbox.path("agent.json").exists());
}

#[test]
fn the_start_note_is_the_first_line_of_the_standard_error() {
    let (mut reading, writing) = std::io::pipe().unwrap();
    let sandbox = Sandbox::start_with(Stdio::null(), writing.into(), |c| {
        c.start_mark = Some("aMarkThatNoFolderHasByChance".to_owned());
        c.command = Some(SandboxCommand {
            argv: sh("echo mine >&2; env > seen"),
            is_work: true,
        });
    });
    let mut control = sandbox.first_control();
    control.give_identity();
    assert_eq!(control.wait_end(), End::Exited(0));
    // The command is not told of it.
    let seen = std::fs::read_to_string(sandbox.path("home/seen")).unwrap();
    assert!(!seen.contains("aMarkThatNoFolderHasByChance"), "{seen}");
    drop(control);
    drop(sandbox);
    let mut text = String::new();
    reading.read_to_string(&mut text).unwrap();
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some(start_note("aMarkThatNoFolderHasByChance").as_str())
    );
    assert!(lines.any(|line| line == "mine"), "{text}");
}

#[test]
fn the_command_starts_with_the_first_identity() {
    let sandbox = Sandbox::start(|c| {
        c.command = Some(SandboxCommand {
            argv: sh("cp \"$IDENTITY/token\" copy; exit 7"),
            is_work: true,
        });
        let dir = c.identity_dir.to_str().unwrap().to_owned();
        c.env.insert("IDENTITY".to_owned(), dir);
    });
    let mut control = sandbox.first_control();
    assert_eq!(control.status().state, UserState::Waiting);
    control.give_identity();
    assert_eq!(control.wait_end(), End::Exited(7));
    let status = control.status();
    assert!(!status.busy);
    assert!(status.ended_at_ms.is_some_and(|at| at <= now_ms()));
    let copy = std::fs::read_to_string(sandbox.path("home/copy")).unwrap();
    assert_eq!(copy, "the-first-token");
}

#[test]
fn the_endpoints_and_the_trust_file_win_over_the_environment() {
    let script =
        r#"printf '%s|' "${SPARK_REMOTE-none}" "${KRISHIV_APPS_URL-none}" "$SSL_CERT_FILE" > seen"#;
    let sandbox = Sandbox::start(|c| {
        for name in ["SPARK_REMOTE", "KRISHIV_APPS_URL", "SSL_CERT_FILE"] {
            c.env.insert(name.to_owned(), "its-own".to_owned());
        }
    });
    sandbox.first_control().give_identity();
    let mut control = sandbox.control();
    let seen = || {
        sandbox.sh(script).ok();
        std::fs::read_to_string(sandbox.path("home/seen")).unwrap()
    };
    let trust = sandbox.path("identity/trust.pem");
    let trust = trust.to_str().unwrap();
    // Without the file, the sandbox's own endpoints stay. The trust file is always the platform's.
    assert_eq!(seen(), format!("its-own|its-own|{trust}|"));

    let file = r#"{"version":1,"endpoints":[{"kind":"connect","url":"sc://router:8443"}]}"#;
    let put = identity(&[("endpoints.json", file)], &[]);
    assert_eq!(control.ask(&put), ControlReply::Done);
    assert_eq!(seen(), format!("sc://router:8443|none|{trust}|"));

    let put = identity(&[("endpoints.json", "{}")], &[]);
    refused_control(&control.ask(&put), RefusalCode::Invalid);
    assert_eq!(seen(), format!("sc://router:8443|none|{trust}|"));
}

#[test]
fn busy_is_work_or_an_operation() {
    let (_sandbox, mut control) = Sandbox::with_command("sleep 60");
    assert!(control.status().busy);

    let sandbox = Sandbox::ready();
    let mut control = sandbox.control();
    assert!(!control.status().busy);
    let running = sandbox.begin(exec(sh("sleep 60")));
    until(|| control.status().busy.then_some(()));
    drop(running);
    until(|| (!control.status().busy).then_some(()));
    assert!(control.status().last_activity_ms.is_some());
}

#[test]
fn a_signal_is_not_an_exit_code() {
    let (_sandbox, mut control) = Sandbox::with_command("kill -SEGV $$");
    assert_eq!(control.wait_end(), End::Signalled(11));
}

#[test]
fn the_values_are_read_after_the_end_only() {
    let script = "until [ -e go ]; do sleep 0.02; done; printf 41 > \"$KRISHIV_TASK_VALUES_FILE\"";
    let (sandbox, mut control) = Sandbox::with_command(script);
    refused_control(&control.ask(&ControlRequest::Values), RefusalCode::NotReady);
    std::fs::write(sandbox.path("home/go"), "").unwrap();
    assert_eq!(control.wait_end(), End::Exited(0));
    let values = ControlReply::Values(Bytes(b"41".to_vec()));
    assert_eq!(control.ask(&ControlRequest::Values), values);
    // What somebody writes there later is not the command's.
    std::fs::write(sandbox.path("home/values"), "42").unwrap();
    assert_eq!(control.ask(&ControlRequest::Values), values);
}

#[test]
fn a_command_that_wrote_no_values_left_none() {
    let (_sandbox, mut control) = Sandbox::with_command("true");
    control.wait_end();
    let none = ControlReply::Values(Bytes(Vec::new()));
    assert_eq!(control.ask(&ControlRequest::Values), none);
}

#[test]
fn values_behind_a_link_are_refused() {
    let sandbox = Sandbox::start(|c| {
        c.command = Some(SandboxCommand {
            argv: sh("ln -s \"$SECRET\" \"$KRISHIV_TASK_VALUES_FILE\""),
            is_work: true,
        });
        let secret = c.home.with_file_name("outside").join("secret");
        c.env
            .insert("SECRET".to_owned(), secret.to_str().unwrap().to_owned());
    });
    let mut control = sandbox.first_control();
    control.give_identity();
    assert_eq!(control.wait_end(), End::Exited(0));
    refused_control(&control.ask(&ControlRequest::Values), RefusalCode::Invalid);
}

#[test]
fn values_past_64_kib_are_refused() {
    let script = "head -c 65537 /dev/zero > \"$KRISHIV_TASK_VALUES_FILE\"";
    let (_sandbox, mut control) = Sandbox::with_command(script);
    assert_eq!(control.wait_end(), End::Exited(0));
    refused_control(&control.ask(&ControlRequest::Values), RefusalCode::TooLarge);
}

#[test]
fn a_stop_gives_the_grace_and_then_ends_everything() {
    let (mut sandbox, mut control) = Sandbox::with_command(
        "trap 'echo asked > asked' TERM; setsid sleep 300 & echo $! > child; while :; do sleep 0.05; done",
    );
    let child: u32 = until(|| {
        let text = std::fs::read_to_string(sandbox.path("home/child")).ok()?;
        text.trim().parse().ok()
    });
    assert!(runs(child));
    let begun = Instant::now();
    assert_eq!(stopped(control.ask(&stop(500))), UserState::Ended);
    assert!(begun.elapsed() >= Duration::from_millis(500));
    assert!(sandbox.exit().success());
    assert!(!runs(child));
    assert!(sandbox.path("home/asked").exists());
}

#[test]
fn a_stop_does_not_wait_when_nothing_is_left() {
    let (mut sandbox, mut control) = Sandbox::with_command("exec sleep 300");
    let begun = Instant::now();
    assert_eq!(stopped(control.ask(&stop(60_000))), UserState::Ended);
    assert!(begun.elapsed() < Duration::from_secs(20));
    assert!(sandbox.exit().success());
}

#[test]
fn nothing_starts_after_a_stop() {
    let (sandbox, mut control) =
        Sandbox::with_command("trap '' TERM; echo > up; while :; do sleep 0.05; done");
    until(|| sandbox.path("home/up").exists().then_some(()));
    let mut second = sandbox.control();
    let mut operation = sandbox.data();
    control.send(&stop(3000));
    until(|| {
        let reply = second.ask(&identity(&[("token", "late")], &[]));
        matches!(reply, ControlReply::Refused(r) if r.code == RefusalCode::Stopping).then_some(())
    });
    operation.send(&krishiv_sandbox_protocol::DataRequest::Exec(exec(sh(
        "true",
    ))));
    assert_eq!(operation.finish().end, Err(RefusalCode::Stopping));
}

#[test]
fn the_deadline_ends_everything() {
    let (mut sandbox, mut control) =
        Sandbox::with_command("trap '' TERM; setsid sleep 300 & echo $! > child; wait; sleep 300");
    let child: u32 = until(|| {
        let text = std::fs::read_to_string(sandbox.path("home/child")).ok()?;
        text.trim().parse().ok()
    });
    let at_ms = now_ms() + 300;
    // No reply is awaited: a slow machine may pass the deadline before the agent writes one.
    control.send(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(sandbox.exit().code(), Some(124));
    assert!(!runs(child));
}

/// Where the sandbox has no user of its own, its code may lower the agent's priority. The deadline must hold then too.
#[test]
fn the_deadline_holds_against_user_code_that_takes_the_processor() {
    let mut sandbox = Sandbox::ready();
    let busy = "import os\n\
                os.setpriority(os.PRIO_PROCESS, os.getppid(), 19)\n\
                for _ in range(2 * len(os.sched_getaffinity(0))):\n    \
                    if os.fork() == 0:\n        \
                        while True: pass\n\
                print('busy', flush=True)\n\
                while True: pass\n";
    let mut control = sandbox.control();
    let at_ms = now_ms() + 2000;
    let reply = control.ask(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(reply, ControlReply::Done);
    let _running = sandbox.begin(exec(python(busy)));
    assert_eq!(sandbox.exit().code(), Some(124));
    let late = now_ms() - at_ms;
    assert!((0..15_000).contains(&late), "{late} ms late");
}

/// Every record the agent sent, once it and all that could hold the pipe have ended.
fn records(mut pipe: PipeReader) -> Vec<EndRecord> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes).unwrap();
    let (records, rest) = bytes.as_chunks::<{ EndRecord::LEN }>();
    assert!(rest.is_empty());
    records
        .iter()
        .map(|b| EndRecord::decode(b).unwrap())
        .collect()
}

#[test]
fn the_end_is_recorded_on_the_pipe_once() {
    let from = now_ms();
    let script = "readlink /proc/self/fd/0 > input; exit 7";
    let (mut sandbox, mut control, pipe) = Sandbox::with_record(script);
    assert_eq!(control.wait_end(), End::Exited(7));
    // The user code does not have the pipe.
    let input = std::fs::read_to_string(sandbox.path("home/input")).unwrap();
    assert_eq!(input, "/dev/null\n");
    // The deadline passes after the command's end: the record stays the command's.
    pass_the_deadline_after_the_end(&sandbox, &mut control);
    stopped(control.ask(&stop(0)));
    assert!(sandbox.exit().success());
    let records = records(pipe);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].end, End::Exited(7));
    assert!((from..=now_ms()).contains(&records[0].at_ms));
}

#[test]
fn a_passed_deadline_is_recorded() {
    let (mut sandbox, mut control, pipe) = Sandbox::with_record("sleep 300");
    let at_ms = now_ms() + 100;
    // No reply is awaited: a slow machine may pass the deadline before the agent writes one.
    control.send(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(sandbox.exit().code(), Some(124));
    let ends: Vec<End> = records(pipe).iter().map(|r| r.end).collect();
    assert_eq!(ends, [End::Deadline]);
}

#[test]
fn the_record_goes_to_a_file_of_the_agents_folder() {
    let mut sandbox = Sandbox::start(|c| {
        c.end_file = c.home.parent().map(|root| root.join("end"));
        c.command = Some(SandboxCommand {
            argv: sh("exit 7"),
            is_work: true,
        });
    });
    let file = sandbox.path("end");
    let mut control = sandbox.first_control();
    control.give_identity();
    assert_eq!(control.wait_end(), End::Exited(7));
    let record = std::fs::read(&file).unwrap().try_into().unwrap();
    assert_eq!(EndRecord::decode(&record).unwrap().end, End::Exited(7));
    // The deadline passes after that: the record stays the command's.
    pass_the_deadline_after_the_end(&sandbox, &mut control);
    stopped(control.ask(&stop(0)));
    assert!(sandbox.exit().success());
    assert_eq!(std::fs::read(&file).unwrap(), record);
}

#[test]
fn an_agent_without_the_promised_pipe_does_not_start() {
    let mut sandbox =
        Sandbox::start_with(Stdio::null(), Stdio::inherit(), |c| c.end_on_stdin = true);
    assert_eq!(sandbox.exit().code(), Some(3));
}

/// Sets the deadline to a moment from now, and checks that the agent ends with the exit code of the deadline.
fn pass_the_deadline(sandbox: &mut Sandbox, control: &mut Connection) {
    let at_ms = now_ms() + 300;
    // No reply is awaited: a slow machine may pass the deadline before the agent writes one.
    control.send(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(sandbox.exit().code(), Some(124));
}

/// A file of the home, as the manager asks for it.
fn fetch(sandbox: &Sandbox, path: &str) -> Result<Vec<u8>, RefusalCode> {
    let mut connection = sandbox.connect();
    let opened = connection.open_data_with(Some(CONTROL));
    assert!(matches!(opened, DataReply::Opened(_)), "{opened:?}");
    connection.send(&DataRequest::Get(GetFile {
        path: path.to_owned(),
        max_size: 1000,
    }));
    let mut content = Vec::new();
    loop {
        match connection.next().unwrap() {
            DataReply::Chunk(Bytes(b)) => content.extend(b),
            DataReply::Done => return Ok(content),
            DataReply::Refused(refusal) => return Err(refusal.code),
            other => panic!("{other:?}"),
        }
    }
}

/// Lets the deadline of a sandbox pass whose command has ended, and waits until all that still ran has ended.
fn pass_the_deadline_after_the_end(sandbox: &Sandbox, control: &mut Connection) {
    let at_ms = now_ms();
    let reply = control.ask(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(reply, ControlReply::Done);
    until(|| (sandbox.sh("true").end == Err(RefusalCode::Stopping)).then_some(()));
    until(|| (fetch(sandbox, "no-such-file") == Err(RefusalCode::NotFound)).then_some(()));
}

#[test]
fn what_an_ended_command_left_can_be_read_for_a_while_after_the_deadline() {
    let script = "setsid sleep 300 & echo $! > child; echo result > left; echo 1 > values; exit 7";
    let (mut sandbox, mut control, pipe) = Sandbox::with_record(script);
    assert_eq!(control.wait_end(), End::Exited(7));
    let child = std::fs::read_to_string(sandbox.path("home/child")).unwrap();
    let child: u32 = child.trim().parse().unwrap();
    assert!(runs(child));
    pass_the_deadline_after_the_end(&sandbox, &mut control);

    assert!(!runs(child));
    assert_eq!(fetch(&sandbox, "left"), Ok(b"result\n".to_vec()));
    assert_eq!(control.status().end, Some(End::Exited(7)));
    assert_eq!(
        control.ask(&ControlRequest::Values),
        ControlReply::Values(Bytes(b"1\n".to_vec()))
    );
    // Nothing is written or run any more.
    let file = PutFile {
        path: sandbox.text("home/new"),
        size: 1,
        mode: 0o600,
    };
    let refused = sandbox.data().put(file, &[b"x"]);
    assert!(
        matches!(&refused, Some(DataReply::Refused(r)) if r.code == RefusalCode::Stopping),
        "{refused:?}"
    );
    assert_eq!(sandbox.sh("true").end, Err(RefusalCode::Stopping));

    // Without a stop the agent ends by itself.
    let code = sandbox.exit_within(Duration::from_secs(60)).code();
    assert_eq!(code, Some(124));
    let ends: Vec<End> = records(pipe).iter().map(|r| r.end).collect();
    assert_eq!(ends, [End::Exited(7)]);
}

/// What the command does with the standard error it shares with the agent: it fills the pipe, and then sets it to
/// wait or not.
fn fill(waits: &str) -> String {
    format!(
        "import os, time\n\
         os.set_blocking(2, False)\n\
         try:\n    \
             while True: os.write(2, b'x' * 4096)\n\
         except BlockingIOError: pass\n\
         try:\n    \
             while True: os.write(2, b'x')\n\
         except BlockingIOError: pass\n\
         os.set_blocking(2, {waits})\n\
         open('pid.new', 'w').write(str(os.getpid()))\n\
         os.rename('pid.new', 'pid')\n\
         time.sleep(300)\n"
    )
}

/// The deadline of a sandbox whose command has this program and a pipe as its standard error.
fn deadline_with_a_pipe(program: &str, reader_stays: bool) {
    let (reader, writer) = std::io::pipe().unwrap();
    let mut sandbox = Sandbox::start_with(Stdio::null(), writer.into(), |c| {
        c.command = Some(SandboxCommand {
            argv: python(program),
            is_work: true,
        });
    });
    let mut control = sandbox.first_control();
    control.give_identity();
    let pid: u32 = until(|| {
        let text = std::fs::read_to_string(sandbox.path("home/pid")).ok()?;
        text.parse().ok()
    });
    let reader = reader_stays.then_some(reader);
    pass_the_deadline(&mut sandbox, &mut control);
    assert!(!runs(pid));
    drop(reader);
}

#[test]
fn the_deadline_holds_when_the_log_is_full_and_does_not_wait() {
    deadline_with_a_pipe(&fill("False"), true);
}

#[test]
fn the_deadline_holds_when_nobody_reads_the_log() {
    deadline_with_a_pipe(&fill("True"), true);
}

#[test]
fn the_deadline_holds_when_the_reader_of_the_log_is_gone() {
    let program = "import os, time\n\
                   open('pid.new', 'w').write(str(os.getpid()))\n\
                   os.rename('pid.new', 'pid')\n\
                   time.sleep(300)\n";
    deadline_with_a_pipe(program, false);
}

/// A sandbox in which every process starts the next one and ends, with `step` in between. With it the mark that all
/// of them have on their command line.
fn chain(step: &str) -> (Sandbox, Connection, String) {
    let program = format!(
        "import os\n\
         n = 0\n\
         while True:\n    \
             if os.fork(): os._exit(0)\n    \
             {step}\n    \
             n += 1\n    \
             if n == 50: open('long', 'w').close()\n"
    );
    let mut mark = String::new();
    let sandbox = Sandbox::start(|c| {
        mark = format!("chain of {}", c.home.display());
        let mut argv = python(&program);
        argv.push(mark.clone());
        c.command = Some(SandboxCommand {
            argv,
            is_work: true,
        });
    });
    let mut control = sandbox.first_control();
    control.give_identity();
    until(|| sandbox.path("home/long").exists().then_some(()));
    (sandbox, control, mark)
}

#[test]
fn a_stop_ends_a_chain_of_processes() {
    for step in ["pass", "os.setsid()"] {
        let (mut sandbox, mut control, mark) = chain(step);
        stopped(control.ask(&stop(0)));
        assert!(sandbox.exit().success());
        assert_eq!(marked(&mark), [0_u32; 0], "{step}");
    }
}

#[test]
fn the_deadline_ends_a_chain_of_processes() {
    for step in ["pass", "os.setsid()"] {
        let (mut sandbox, mut control, mark) = chain(step);
        // The command's own process was the first of them.
        assert_eq!(control.wait_end(), End::Exited(0));
        pass_the_deadline_after_the_end(&sandbox, &mut control);
        assert_eq!(marked(&mark), [0_u32; 0], "{step}");
        stopped(control.ask(&stop(0)));
        assert!(sandbox.exit().success());
    }
}
