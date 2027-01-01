// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The sandbox's server: who reaches it, what its connections carry, and what it says about its work.

use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

use krishiv_sandbox_protocol::{
    Bytes, ControlReply, ControlRequest, DataReply, DataRequest, RefusalCode, SandboxCommand,
    SetDeadline, Stop,
};

use crate::support::{Connection, Sandbox, exec, now_ms, python, refused, sh, until};

/// Takes connections for ever. What one sends up to its end comes back in capitals.
const SHOUTS: &str = r#"
import os, socket, threading
server = socket.create_server(("127.0.0.1", int(os.environ["PORT"])), backlog=128)
def talk(c):
    got = b"".join(iter(lambda: c.recv(65536), b""))
    c.sendall(got.upper())
    c.close()
while True:
    threading.Thread(target=talk, args=(server.accept()[0],), daemon=True).start()
"#;

/// Does to its standard input what the first connection sends, and leaves `gone` in its home once that one is closed.
const REPORTS: &str = r#"
import os, socket, time
server = socket.create_server(("127.0.0.1", int(os.environ["PORT"])))
c = server.accept()[0]
while got := c.recv(100):
    os.write(0, got)
open("gone", "w").close()
time.sleep(600)
"#;

/// A port that nobody has now.
fn free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.local_addr().unwrap().port()
}

/// An agent with this program as its server, before its identity.
fn with_server(argv: Vec<String>) -> Sandbox {
    Sandbox::start(|c| {
        c.limits.inet = true;
        c.command = Some(SandboxCommand {
            argv,
            is_work: false,
            port: Some(free_port()),
        });
    })
}

/// Asks for the server once.
fn ask(sandbox: &Sandbox) -> (Connection, Option<DataReply>) {
    let mut connection = sandbox.data();
    connection.send(&DataRequest::Connect);
    let reply = connection.next();
    (connection, reply)
}

/// A connection to the server, once it listens.
fn connect(sandbox: &Sandbox) -> Connection {
    until(|| match ask(sandbox) {
        (connection, Some(DataReply::Connected)) => Some(connection),
        (_, reply) => {
            refused(reply, RefusalCode::NotReady);
            None
        }
    })
}

fn say(connection: &mut Connection, bytes: &[u8]) {
    connection.send(&DataRequest::Chunk(Bytes(bytes.to_vec())));
}

#[test]
fn bytes_go_both_ways_and_each_side_closes_its_own() {
    let sandbox = with_server(python(SHOUTS));
    let mut control = sandbox.first_control();
    control.give_identity();

    let mut first = connect(&sandbox);
    let mut second = connect(&sandbox);
    say(&mut first, b"first ");
    say(&mut second, b"second");
    say(&mut first, b"again");
    for (connection, expected) in [(&mut first, "FIRST AGAIN"), (&mut second, "SECOND")] {
        connection.send(&DataRequest::End);
        let mut got = Vec::new();
        loop {
            match connection.next() {
                Some(DataReply::Chunk(Bytes(bytes))) => got.extend(bytes),
                Some(DataReply::Done) => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(String::from_utf8(got).unwrap(), expected);
    }
}

#[test]
fn a_large_answer_arrives_whole() {
    let sandbox = with_server(python(SHOUTS));
    sandbox.first_control().give_identity();
    let mut connection = connect(&sandbox);
    let piece = vec![b'a'; 64 * 1024];
    for _ in 0..50 {
        say(&mut connection, &piece);
    }
    connection.send(&DataRequest::End);
    let mut got = 0;
    loop {
        match connection.next() {
            Some(DataReply::Chunk(Bytes(bytes))) => {
                assert!(bytes.iter().all(|b| *b == b'A'));
                got += bytes.len();
            }
            Some(DataReply::Done) => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(got, 50 * piece.len());
}

#[test]
fn there_is_no_connection_without_a_server() {
    refused(ask(&Sandbox::ready()).1, RefusalCode::NotFound);

    // Its server is not started before the identity, and is gone after its end.
    let sandbox = with_server(sh("exit 3"));
    refused(ask(&sandbox).1, RefusalCode::NotReady);
    let mut control = sandbox.first_control();
    control.give_identity();
    control.wait_end();
    refused(ask(&sandbox).1, RefusalCode::NotFound);
}

#[test]
fn only_bytes_follow_a_connect() {
    let sandbox = with_server(python(SHOUTS));
    sandbox.first_control().give_identity();
    let mut connection = connect(&sandbox);
    connection.send(&DataRequest::Exec(exec(sh("true"))));
    refused(connection.next(), RefusalCode::Invalid);
}

#[test]
fn an_open_connection_is_neither_work_nor_activity() {
    let sandbox = with_server(python(SHOUTS));
    let mut control = sandbox.first_control();
    control.give_identity();
    let mut connection = connect(&sandbox);
    let before = control.status();
    assert!(!before.busy);
    say(&mut connection, b"something");
    std::thread::sleep(Duration::from_millis(200));
    let after = control.status();
    assert!(!after.busy);
    assert_eq!(after.last_activity_ms, before.last_activity_ms);
}

#[test]
fn the_server_says_whether_it_works() {
    let sandbox = with_server(python(REPORTS));
    let mut control = sandbox.first_control();
    control.give_identity();
    let mut connection = connect(&sandbox);
    let started = control.status().last_activity_ms;
    say(&mut connection, b"1");
    until(|| control.status().busy.then_some(()));
    say(&mut connection, b"0");
    until(|| (!control.status().busy).then_some(()));
    assert!(control.status().last_activity_ms > started);
}

#[test]
fn a_server_that_says_it_works_is_stopped_all_the_same() {
    let busy = "printf 1 >&0; sleep 600";
    let mut sandbox = with_server(sh(busy));
    let mut control = sandbox.first_control();
    control.give_identity();
    until(|| control.status().busy.then_some(()));
    let reply = control.ask(&ControlRequest::Stop(Stop { grace_ms: 1000 }));
    let ControlReply::Status(status) = reply else {
        panic!("{reply:?}");
    };
    assert!(!status.busy);
    sandbox.exit();

    let mut sandbox = with_server(sh(busy));
    let mut control = sandbox.first_control();
    control.give_identity();
    until(|| control.status().busy.then_some(()));
    let at_ms = now_ms() + 300;
    let reply = control.ask(&ControlRequest::SetDeadline(SetDeadline { at_ms }));
    assert_eq!(reply, ControlReply::Done);
    sandbox.exit();
}

#[test]
fn a_caller_who_goes_closes_the_servers_side() {
    let sandbox = with_server(python(REPORTS));
    sandbox.first_control().give_identity();
    let connection = connect(&sandbox);
    drop(connection);
    until(|| sandbox.path("home/gone").exists().then_some(()));
}

#[test]
fn the_end_of_the_server_closes_its_connections() {
    let program = r#"
import os, socket
server = socket.create_server(("127.0.0.1", int(os.environ["PORT"])))
server.accept()[0].recv(1)
"#;
    let sandbox = with_server(python(program));
    let mut control = sandbox.first_control();
    control.give_identity();
    let mut connection = connect(&sandbox);
    say(&mut connection, b"x");
    assert_eq!(connection.next(), Some(DataReply::Done));
    control.wait_end();
}

#[test]
fn many_connections_leave_room_for_commands() {
    let sandbox = with_server(python(SHOUTS));
    sandbox.first_control().give_identity();
    let first = connect(&sandbox);
    let mut others: Vec<Connection> = (1..64).map(|_| connect(&sandbox)).collect();
    refused(ask(&sandbox).1, RefusalCode::NotReady);
    assert_eq!(sandbox.sh("echo here").ok(), "here\n");
    others.pop();
    others.push(connect(&sandbox));
    drop(first);
}
