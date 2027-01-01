// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Who may open which channel, and commands over the data channel.

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_sandbox_protocol::{
    Bytes, ControlReply, ControlRequest, Credential, DataReply, DataRequest, End, ListFiles, Open,
    OpenData, RefusalCode, Sensitive, VERSION,
};

use crate::support::{
    Sandbox, bootstrap, control, exec, identity, python, refused, refused_control, runs, sh, until,
};

#[test]
fn the_bootstrap_credential_is_good_once() {
    let sandbox = Sandbox::start(|_| {});
    // Nothing but the bootstrap credential opens the first connection.
    refused_control(&sandbox.open_control(control()).1, RefusalCode::NotAllowed);
    let wrong = Credential::Bootstrap {
        bootstrap: Sensitive::new("wrong"),
        control: Sensitive::new("mine"),
    };
    refused_control(&sandbox.open_control(wrong).1, RefusalCode::NotAllowed);

    drop(sandbox.first_control());
    refused_control(
        &sandbox.open_control(bootstrap()).1,
        RefusalCode::NotAllowed,
    );
    sandbox.control();
}

#[test]
fn another_sandboxs_name_is_refused() {
    let sandbox = Sandbox::ready();
    let mut connection = sandbox.connect();
    let reply = connection.ask(&ControlRequest::Open(Open {
        version: VERSION,
        sandbox: "sbx_other".to_owned(),
        credential: control(),
    }));
    refused_control(&reply, RefusalCode::NotAllowed);

    let mut connection = sandbox.connect();
    connection.send(&DataRequest::Open(OpenData {
        version: VERSION,
        sandbox: "sbx_other".to_owned(),
        control: None,
    }));
    refused(connection.next(), RefusalCode::NotAllowed);
}

#[test]
fn a_user_who_is_no_peer_is_not_answered() {
    let sandbox = Sandbox::start(|c| {
        let krishiv_sandbox_protocol::Endpoint::Unix { peers, .. } = &mut c.endpoint else {
            panic!();
        };
        *peers = vec![4_000_000];
    });
    let mut connection = sandbox.connect();
    assert!(connection.next::<ControlReply>().is_none());
}

#[test]
fn each_channel_takes_its_own_requests_only() {
    let sandbox = Sandbox::ready();
    let mut connection = sandbox.control();
    connection.send(&DataRequest::List(ListFiles {
        path: sandbox.text("home"),
        max_entries: 10,
    }));
    if let Some(reply) = connection.next::<ControlReply>() {
        refused_control(&reply, RefusalCode::NotAllowed);
    }

    let mut connection = sandbox.data();
    connection.send(&ControlRequest::Status);
    if let Some(reply) = connection.next() {
        refused(Some(reply), RefusalCode::NotAllowed);
    }
}

#[test]
fn a_request_before_the_opening_is_refused() {
    let sandbox = Sandbox::ready();
    let mut connection = sandbox.connect();
    refused_control(
        &connection.ask(&ControlRequest::Status),
        RefusalCode::NotAllowed,
    );
    let mut connection = sandbox.connect();
    connection.send(&DataRequest::Exec(exec(sh("true"))));
    refused(connection.next(), RefusalCode::NotAllowed);
}

#[test]
fn no_command_runs_before_the_identity() {
    let sandbox = Sandbox::start(|_| {});
    let _control = sandbox.first_control();
    assert_eq!(sandbox.sh("true").end, Err(RefusalCode::NotReady));
}

#[test]
fn the_identity_is_replaced_and_removed() {
    let sandbox = Sandbox::ready();
    let mut control = sandbox.control();
    let put = identity(&[("token", "second"), ("db-password", "p")], &[]);
    assert_eq!(control.ask(&put), ControlReply::Done);
    let dir = sandbox.text("identity");
    assert_eq!(sandbox.sh(&format!("cat {dir}/token")).ok(), "second");
    assert_eq!(
        control.ask(&identity(&[], &["db-password"])),
        ControlReply::Done
    );
    let names = sandbox.sh(&format!("ls -A {dir}")).ok();
    assert_eq!(names.lines().collect::<Vec<_>>(), ["token", "trust.pem"]);
    // The image's trust roots are there though nobody sent any.
    let trust = std::fs::read_to_string(sandbox.path("identity/trust.pem")).unwrap();
    assert!(trust.contains("BEGIN CERTIFICATE"));
    // User code reads it and cannot change it.
    let write = sandbox.sh(&format!("echo mine > {dir}/token"));
    assert_ne!(write.end, Ok(End::Exited(0)));
}

#[test]
fn a_command_has_input_output_and_an_end() {
    let sandbox = Sandbox::ready();
    let mut running = sandbox.begin(exec(sh("cat; echo done >&2; exit 3")));
    running.send(&DataRequest::Chunk(Bytes(b"one ".to_vec())));
    running.send(&DataRequest::Chunk(Bytes(b"two".to_vec())));
    running.send(&DataRequest::End);
    let output = running.finish();
    assert_eq!(output.stdout, "one two");
    assert_eq!(output.stderr, "done\n");
    assert_eq!(output.end, Ok(End::Exited(3)));
}

#[test]
fn a_command_has_the_configured_variables_and_no_others() {
    let sandbox = Sandbox::ready();
    let mut own = exec(sh("env; pwd"));
    own.env = BTreeMap::from([("MINE".to_owned(), "1".to_owned())]);
    let text = sandbox.begin(own).finish().ok();
    let home = sandbox.text("home");
    for line in ["FROM_CONFIG=yes", "MINE=1", &format!("HOME={home}"), &home] {
        assert!(text.lines().any(|l| l == line), "{line} is not in\n{text}");
    }
    assert!(!text.contains("FROM_AGENT"));
    assert!(!text.contains("credential"));
}

#[test]
fn large_output_arrives_whole() {
    let sandbox = Sandbox::ready();
    let output = sandbox.sh("head -c 5000000 /dev/zero | tr '\\0' x");
    assert_eq!(output.ok().len(), 5_000_000);
}

#[test]
fn a_timeout_ends_the_command_and_not_the_sandbox() {
    let sandbox = Sandbox::ready();
    let mut slow = exec(sh("sleep 300 & echo $!; wait"));
    slow.timeout_ms = Some(500);
    let output = sandbox.begin(slow).finish();
    assert_eq!(output.end, Err(RefusalCode::Timeout));
    let child: u32 = output.stdout.trim().parse().unwrap();
    until(|| (!runs(child)).then_some(()));
    assert_eq!(sandbox.sh("echo here").ok(), "here\n");
}

#[test]
fn a_command_ends_with_its_connection() {
    let sandbox = Sandbox::ready();
    let mut running = sandbox.begin(exec(sh("echo $$; exec sleep 300")));
    let Some(DataReply::Stdout(Bytes(text))) = running.next() else {
        panic!("no output");
    };
    let pid: u32 = String::from_utf8(text).unwrap().trim().parse().unwrap();
    assert!(runs(pid));
    drop(running);
    until(|| (!runs(pid)).then_some(()));
}

#[test]
fn a_background_process_does_not_hold_a_command_open() {
    let sandbox = Sandbox::ready();
    let begun = std::time::Instant::now();
    assert_eq!(sandbox.sh("sleep 300 & echo out").ok(), "out\n");
    assert!(begun.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_command_that_cannot_start_says_so() {
    let sandbox = Sandbox::ready();
    let missing = sandbox.begin(exec(vec!["/no/such/program".to_owned()]));
    assert_eq!({ missing }.finish().end, Ok(End::Exited(127)));
    assert_eq!(
        sandbox.begin(exec(Vec::new())).finish().end,
        Err(RefusalCode::Invalid)
    );
    let mut elsewhere = exec(sh("true"));
    elsewhere.cwd = Some("relative".to_owned());
    assert_eq!(
        sandbox.begin(elsewhere).finish().end,
        Err(RefusalCode::Invalid)
    );
}

#[test]
fn many_commands_run_at_once() {
    let sandbox = Sandbox::ready();
    let mut all: Vec<_> = (0..20)
        .map(|n| sandbox.begin(exec(python(&format!("print({n})")))))
        .collect();
    for (n, running) in all.iter_mut().enumerate() {
        assert_eq!(running.finish().ok(), format!("{n}\n"));
    }
}
