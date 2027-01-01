// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The frames of the two channels: every one reads back, a partial one waits, and what does not belong is refused.

use std::collections::BTreeMap;
use std::fmt::Debug;

use krishiv_sandbox_protocol::{
    Bytes, ChannelFrame, ControlReply, ControlRequest, Credential, DataReply, DataRequest, End,
    Entry, EntryKind, Exec, FileName, FrameError, GetFile, HEADER_LEN, IdentityFile, ListFiles,
    Open, OpenData, Opened, PutFile, PutIdentity, Refusal, RefusalCode, Sensitive, SetDeadline,
    Status, Stop, UserState, VERSION, decode, encode,
};
use proptest::prelude::*;

type Failure = Box<dyn std::error::Error>;

fn control_requests() -> Result<Vec<ControlRequest>, Failure> {
    let open = |credential| {
        ControlRequest::Open(Open {
            version: VERSION,
            sandbox: "sbx_1".into(),
            credential,
        })
    };
    Ok(vec![
        open(Credential::Bootstrap {
            bootstrap: Sensitive::new("first"),
            control: Sensitive::new("later"),
        }),
        open(Credential::Control(Sensitive::new("later"))),
        ControlRequest::PutIdentity(PutIdentity {
            files: vec![IdentityFile {
                name: "token".parse()?,
                content: Sensitive::new("header.body.signature"),
            }],
            remove: vec!["internal-token".parse()?],
        }),
        ControlRequest::SetDeadline(SetDeadline { at_ms: 1 }),
        ControlRequest::Stop(Stop { grace_ms: 10_000 }),
        ControlRequest::Status,
        ControlRequest::Values,
    ])
}

fn control_replies() -> Vec<ControlReply> {
    let mut all = vec![
        ControlReply::Opened(Opened { version: VERSION }),
        ControlReply::Done,
        ControlReply::Refused(Refusal {
            code: RefusalCode::NotReady,
            message: "no identity yet".into(),
        }),
        ControlReply::Values(Bytes(br#"{"rows":12}"#.to_vec())),
    ];
    for end in [
        None,
        Some(End::Exited(-1)),
        Some(End::Signalled(9)),
        Some(End::OutOfMemory),
        Some(End::Deadline),
        Some(End::Unknown),
    ] {
        all.push(ControlReply::Status(Status {
            state: end.map_or(UserState::Ready, |_| UserState::Ended),
            end,
            ended_at_ms: end.map(|_| 5),
            busy: end.is_none(),
            last_activity_ms: Some(4),
        }));
    }
    all
}

fn data_requests() -> Vec<DataRequest> {
    vec![
        DataRequest::Open(OpenData {
            version: VERSION,
            sandbox: "sbx_1".into(),
            control: None,
        }),
        DataRequest::Open(OpenData {
            version: VERSION,
            sandbox: "sbx_1".into(),
            control: Some(Sensitive::new("later")),
        }),
        DataRequest::Exec(Exec {
            argv: vec!["python".into(), "-c".into(), "print(1)".into()],
            env: BTreeMap::from([("A".into(), "b".into())]),
            cwd: Some("/work".into()),
            timeout_ms: Some(300_000),
        }),
        DataRequest::Put(PutFile {
            path: "/work/a".into(),
            size: 3,
            mode: 0o600,
        }),
        DataRequest::Get(GetFile {
            path: "/work/a".into(),
            max_size: 3,
        }),
        DataRequest::List(ListFiles {
            path: "/work".into(),
            max_entries: 10,
        }),
        DataRequest::Chunk(Bytes(vec![0, 255, 10])),
        DataRequest::Chunk(Bytes(Vec::new())),
        DataRequest::End,
        DataRequest::Connect,
    ]
}

fn data_replies() -> Vec<DataReply> {
    vec![
        DataReply::Opened(Opened { version: VERSION }),
        DataReply::Stdout(Bytes(vec![1])),
        DataReply::Stderr(Bytes(vec![2])),
        DataReply::Chunk(Bytes(vec![3])),
        DataReply::Exited(End::Exited(0)),
        DataReply::Entries(vec![Entry {
            name: "a".into(),
            kind: EntryKind::File,
            size: 3,
        }]),
        DataReply::Refused(Refusal {
            code: RefusalCode::HelperLost,
            message: "the file helper ended".into(),
        }),
        DataReply::Done,
        DataReply::Connected,
    ]
}

/// Every frame reads back, and at every cut before its end the reader waits for more.
fn reads_back<F: ChannelFrame + PartialEq + Debug>(all: &[F]) -> Result<(), Failure> {
    for frame in all {
        let bytes = encode(frame)?;
        assert!(F::KINDS.contains(&frame.kind()), "{frame:?}");
        for cut in 0..bytes.len() {
            assert_eq!(decode::<F>(&bytes[..cut])?, None, "{frame:?} cut at {cut}");
        }
        let mut two = bytes.clone();
        two.extend_from_slice(&bytes);
        let (back, used) = decode::<F>(&two)?.ok_or("a whole frame was not read")?;
        assert_eq!(&back, frame);
        assert_eq!(used, bytes.len(), "the second frame was touched");
    }
    Ok(())
}

#[test]
fn every_frame_reads_back_and_a_partial_one_waits() -> Result<(), Failure> {
    reads_back(&control_requests()?)?;
    reads_back(&control_replies())?;
    reads_back(&data_requests())?;
    reads_back(&data_replies())
}

/// `F` refuses every frame of `others` from its kind byte alone.
fn refuses<F: ChannelFrame + PartialEq + Debug, G: ChannelFrame>(
    others: &[G],
) -> Result<(), Failure> {
    for other in others {
        let bytes = encode(other)?;
        let wrong = Err(FrameError::WrongChannel(other.kind()));
        assert_eq!(decode::<F>(&bytes), wrong);
        assert_eq!(decode::<F>(&bytes[..=HEADER_LEN]), wrong);
    }
    Ok(())
}

#[test]
fn a_frame_of_another_channel_or_direction_is_refused() -> Result<(), Failure> {
    refuses::<ControlRequest, _>(&data_requests())?;
    refuses::<ControlRequest, _>(&control_replies())?;
    refuses::<DataRequest, _>(&control_requests()?)?;
    refuses::<DataRequest, _>(&data_replies())?;
    refuses::<ControlReply, _>(&control_requests()?)?;
    refuses::<ControlReply, _>(&data_replies())?;
    refuses::<DataReply, _>(&control_replies())?;
    refuses::<DataReply, _>(&data_requests())
}

#[test]
fn the_length_is_refused_before_the_payload_arrives() {
    let claim = |len: usize| u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes();
    let max = ControlRequest::MAX_LEN;
    assert_eq!(
        decode::<ControlRequest>(&claim(max + 1)),
        Err(FrameError::TooLarge { len: max + 1, max })
    );
    assert_eq!(decode::<ControlRequest>(&claim(max)), Ok(None));
    assert_eq!(decode::<ControlRequest>(&claim(0)), Err(FrameError::Empty));
    let over = DataRequest::Chunk(Bytes(vec![0; DataRequest::MAX_LEN]));
    assert_eq!(
        encode(&over),
        Err(FrameError::TooLarge {
            len: DataRequest::MAX_LEN + 1,
            max: DataRequest::MAX_LEN
        })
    );
    let full = DataRequest::Chunk(Bytes(vec![0; DataRequest::MAX_LEN - 1]));
    assert!(encode(&full).is_ok());
}

#[test]
fn a_kind_nobody_has_is_unknown_and_a_status_with_a_payload_is_malformed() {
    assert_eq!(
        decode::<ControlRequest>(&[0, 0, 0, 1, 0x1f]),
        Err(FrameError::UnknownKind(0x1f))
    );
    assert_eq!(
        decode::<ControlRequest>(&[0, 0, 0, 1, 0xff]),
        Err(FrameError::UnknownKind(0xff))
    );
    assert_eq!(
        decode::<ControlRequest>(&[0, 0, 0, 2, 0x05, b'x']),
        Err(FrameError::Malformed {
            kind: 0x05,
            line: 0,
            column: 0
        })
    );
}

/// The bytes on the wire, pinned: an agent in a running sandbox is older than the manager after an upgrade.
#[test]
fn the_wire_form_is_pinned() -> Result<(), Failure> {
    let text = |bytes: Vec<u8>| String::from_utf8(bytes);
    assert_eq!(
        text(encode(&ControlRequest::SetDeadline(SetDeadline {
            at_ms: 7
        }))?)?,
        "\0\0\0\u{c}\u{3}{\"at_ms\":7}"
    );
    let open = encode(&control_requests()?[0])?;
    assert_eq!(
        text(open[HEADER_LEN + 1..].to_vec())?,
        r#"{"version":1,"sandbox":"sbx_1","credential":{"bootstrap":{"bootstrap":"first","control":"later"}}}"#
    );
    for (n, json) in [
        r#"{"version":1,"sandbox":"sbx_1"}"#,
        r#"{"version":1,"sandbox":"sbx_1","control":"later"}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let open = encode(&data_requests()[n])?;
        assert_eq!(text(open[HEADER_LEN + 1..].to_vec())?, json);
    }
    assert_eq!(
        text(encode(&DataReply::Exited(End::Exited(3)))?[HEADER_LEN + 1..].to_vec())?,
        r#"{"exited":3}"#
    );
    assert_eq!(encode(&DataRequest::End)?, [0, 0, 0, 1, 0x46]);
    assert_eq!(encode(&DataRequest::Connect)?, [0, 0, 0, 1, 0x47]);
    assert_eq!(encode(&DataReply::Connected)?, [0, 0, 0, 1, 0x68]);
    assert_eq!(encode(&ControlRequest::Values)?, [0, 0, 0, 1, 0x06]);
    assert_eq!(
        encode(&ControlReply::Values(Bytes(b"{}".to_vec())))?,
        [0, 0, 0, 3, 0x24, b'{', b'}']
    );
    Ok(())
}

#[test]
fn a_newer_side_can_add_a_field_or_a_refusal_code() -> Result<(), Failure> {
    let frame = |kind: u8, json: &str| {
        let mut out = u32::try_from(json.len() + 1)
            .unwrap_or(0)
            .to_be_bytes()
            .to_vec();
        out.push(kind);
        out.extend_from_slice(json.as_bytes());
        out
    };
    let (deadline, _) =
        decode::<ControlRequest>(&frame(0x03, r#"{"at_ms":7,"later":true}"#))?.ok_or("no frame")?;
    assert_eq!(
        deadline,
        ControlRequest::SetDeadline(SetDeadline { at_ms: 7 })
    );
    let (reply, _) = decode::<DataReply>(&frame(0x63, r#"{"code":"later","message":"m"}"#))?
        .ok_or("no frame")?;
    assert_eq!(
        reply,
        DataReply::Refused(Refusal {
            code: RefusalCode::Unknown,
            message: "m".into()
        })
    );
    // A new way to end, with and without a value, and a new state: the rest of the report is still read.
    for end in [
        r#""evicted""#,
        r#"{"evicted":3}"#,
        r#"{"evicted":{"by":"x"}}"#,
    ] {
        let json = format!(r#"{{"state":"later","end":{end},"ended_at_ms":5,"busy":false}}"#);
        let (reply, _) = decode::<ControlReply>(&frame(0x21, &json))?.ok_or("no frame")?;
        let ControlReply::Status(status) = reply else {
            return Err(format!("{reply:?}").into());
        };
        assert_eq!(
            (status.state, status.end, status.ended_at_ms),
            (UserState::Unknown, Some(End::Unknown), Some(5)),
            "{end}"
        );
    }
    Ok(())
}

#[test]
fn a_secret_or_content_is_never_printed() -> Result<(), Failure> {
    let shown = format!(
        "{:?} {:?} {:?}",
        control_requests()?,
        control_replies(),
        data_requests()
    );
    for hidden in ["first", "later", "header.body", "print(1)", "rows"] {
        assert!(!shown.contains(hidden), "{hidden} in {shown}");
    }
    // A malformed payload that holds a token: the error names the place only.
    let mut bytes = vec![0, 0, 0, 14, 0x02];
    bytes.extend_from_slice(br#""secret-token"#);
    let error = decode::<ControlRequest>(&bytes)
        .err()
        .ok_or("a broken payload was read")?;
    assert!(matches!(error, FrameError::Malformed { kind: 0x02, .. }));
    assert!(!format!("{error} {error:?}").contains("secret"), "{error}");
    Ok(())
}

#[test]
fn an_identity_file_cannot_leave_its_directory() {
    for good in ["token", "trust.pem", "DB_PASSWORD", "a-b.c"] {
        assert!(good.parse::<FileName>().is_ok(), "{good}");
    }
    let long = "a".repeat(FileName::MAX_LEN + 1);
    for bad in [
        "",
        ".",
        "..",
        ".hidden",
        "a/b",
        "/etc/passwd",
        "a\0",
        "é",
        "a b",
        &long,
    ] {
        assert!(bad.parse::<FileName>().is_err(), "{bad:?}");
        let json = serde_json::to_string(bad).unwrap_or_default();
        assert!(serde_json::from_str::<FileName>(&json).is_err(), "{bad:?}");
    }
    assert!("token".parse::<FileName>().is_ok_and(|n| n.is_platform()));
    assert!("Token".parse::<FileName>().is_ok_and(|n| !n.is_platform()));
}

proptest! {
    /// Bytes from the other side never make the reader panic, and it never claims more than it was given.
    #[test]
    fn any_bytes_are_read_or_refused(bytes in proptest::collection::vec(any::<u8>(), 0..64), kind in 0u8..=0x7f) {
        let mut framed = u32::try_from(bytes.len() + 1).unwrap_or(0).to_be_bytes().to_vec();
        framed.push(kind);
        framed.extend_from_slice(&bytes);
        for buffer in [&bytes, &framed] {
            for used in [
                decode::<ControlRequest>(buffer).ok().flatten().map(|f| f.1),
                decode::<ControlReply>(buffer).ok().flatten().map(|f| f.1),
                decode::<DataRequest>(buffer).ok().flatten().map(|f| f.1),
                decode::<DataReply>(buffer).ok().flatten().map(|f| f.1),
            ]
            .into_iter()
            .flatten()
            {
                prop_assert!(used > HEADER_LEN && used <= buffer.len());
            }
        }
    }
}
