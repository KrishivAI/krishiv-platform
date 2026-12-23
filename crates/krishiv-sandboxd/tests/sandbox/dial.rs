// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! `krishiv-sandboxd dial`, against ports of this machine.

use std::net::TcpListener;
use std::process::Command;

#[test]
fn every_port_gets_a_word_for_what_became_of_it() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let open = listener.local_addr().unwrap().port();
    // Port 1 takes root to listen on, and nothing does.
    let out = Command::new(env!("CARGO_BIN_EXE_krishiv-sandboxd"))
        .args(["dial", "127.0.0.1", "1", &open.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("1=refused {open}=connected\n")
    );
}

#[test]
fn a_name_of_the_hosts_file_is_dialled_and_another_one_is_not() {
    // Which of the two the hosts file gives for `localhost` is the machine's choice.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let _other = TcpListener::bind(("::1", port));
    let dial = |name: &str| {
        Command::new(env!("CARGO_BIN_EXE_krishiv-sandboxd"))
            .args(["dial", name, &port.to_string()])
            .output()
            .unwrap()
    };
    let known = dial("localhost");
    assert!(known.status.success());
    assert_eq!(
        String::from_utf8(known.stdout).unwrap(),
        format!("{port}=connected\n")
    );

    let unknown = dial("krishiv-no-such-host.invalid");
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
}

#[test]
fn wrong_arguments_are_a_usage_error() {
    let out = Command::new(env!("CARGO_BIN_EXE_krishiv-sandboxd"))
        .args(["dial", "127.0.0.1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
