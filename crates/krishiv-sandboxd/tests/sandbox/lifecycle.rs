// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Start, stop, the deadline, and what is known after the end.

use std::io::{PipeReader, Read as _};
use std::process::Stdio;
use std::time::{Duration, Instant};

use krishiv_sandbox_protocol::{
    Bytes, ControlReply, ControlRequest, End, EndRecord, RefusalCode, SandboxCommand, SetDeadline,
    Stop, UserState,
};

use crate::support::{Sandbox, exec, identity, now_ms, refused_control, runs, sh, until};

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
    let reply = control.ask(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(reply, ControlReply::Done);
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
    let _running = sandbox.begin(exec(crate::support::python(busy)));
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
    let at_ms = now_ms();
    control.ask(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(sandbox.exit().code(), Some(124));
    let records = records(pipe);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].end, End::Exited(7));
    assert!((from..=now_ms()).contains(&records[0].at_ms));
}

#[test]
fn a_passed_deadline_is_recorded() {
    let (mut sandbox, mut control, pipe) = Sandbox::with_record("sleep 300");
    let at_ms = now_ms() + 100;
    control.ask(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(sandbox.exit().code(), Some(124));
    let ends: Vec<End> = records(pipe).iter().map(|r| r.end).collect();
    assert_eq!(ends, [End::Deadline]);
}

#[test]
fn an_agent_without_the_promised_pipe_does_not_start() {
    let mut sandbox = Sandbox::start_with(Stdio::null(), |c| c.end_on_stdin = true);
    assert_eq!(sandbox.exit().code(), Some(3));
}
