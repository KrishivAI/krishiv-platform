// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which tickets the relay takes.
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code: a failure is a failed test"
)]

mod common;

use std::time::{Duration, SystemTime};

use common::{FILE, KERNEL, KID, changed, claims, key, keys, listed, signed, token};
use krishiv_platform_kernel_relay::{KeyList, Right, Subject, TicketError, TicketKeys};
use serde_json::{Value, json};
use uuid::Uuid;

fn after(change: &Value) -> Result<(), TicketError> {
    let now = SystemTime::now();
    keys()
        .verify(&token(&changed(claims(now), change)), now)
        .map(drop)
}

#[test]
fn a_ticket_says_who_what_and_until_when() {
    let now = SystemTime::now();
    let edit = json!({"right": "edit", "generation": 4, "client": "token", "new_claim": 1});
    let ticket = keys()
        .verify(&token(&changed(claims(now), &edit)), now)
        .expect("a ticket");
    let id = |text| Uuid::try_parse(text).expect("an id");
    assert_eq!(ticket.subject, Subject::File(id(FILE)));
    assert_eq!(ticket.person, id("0190a000-0000-7000-8000-0000000000b1"));
    assert_eq!(ticket.org, id("0190a000-0000-7000-8000-0000000000c1"));
    assert_eq!(ticket.workspace, id("0190a000-0000-7000-8000-0000000000d1"));
    assert_eq!((ticket.right, ticket.generation), (Right::Edit, Some(4)));
    assert!(ticket.by_token && ticket.kernel.is_none());
    assert!(ticket.expires > now && ticket.expires <= now + Duration::from_secs(60));

    let run = json!({"right": "run", "kernel_id": KERNEL});
    let ticket = keys()
        .verify(&token(&changed(claims(now), &run)), now)
        .expect("a ticket");
    assert_eq!((ticket.kernel, ticket.by_token), (Some(id(KERNEL)), false));
}

#[test]
fn claims_that_do_not_go_together_are_refused() {
    for change in [
        json!({"right": "edit"}),
        json!({"generation": 1}),
        json!({"right": "run", "generation": 1}),
        json!({"kernel_id": KERNEL}),
        json!({"right": "admin"}),
        json!({"right": null}),
        json!({"file_id": null}),
        json!({"git_copy_id": KERNEL}),
        json!({"file_id": "f1"}),
        json!({"client": "cookie"}),
        json!({"sub": null}),
        json!({"org_id": null}),
        json!({"workspace_id": null}),
        json!({"jti": null}),
        json!({"exp": null}),
        json!({"iat": null}),
        json!({"iat": -1}),
    ] {
        assert_eq!(after(&change), Err(TicketError::Claims), "{change}");
    }
    let copy = json!({"file_id": null, "git_copy_id": KERNEL});
    assert_eq!(after(&copy), Ok(()));
}

#[test]
fn a_token_for_another_service_is_refused() {
    for change in [
        json!({"aud": "krishiv-compute"}),
        json!({"aud": null}),
        json!({"aud": ["krishiv-notebook-relay"]}),
        json!({"iss": "router"}),
        json!({"iss": null}),
    ] {
        assert_eq!(after(&change), Err(TicketError::Audience), "{change}");
    }
}

#[test]
fn a_ticket_lives_for_one_minute() {
    let now = SystemTime::now();
    let at = common::seconds(now);
    let given = |iat: u64, exp: u64| after(&json!({"iat": iat, "exp": exp}));
    assert_eq!(given(at - 100, at - 40), Ok(()), "the clocks may differ");
    for (iat, exp) in [
        (at, at + 61),
        (at - 180, at - 120),
        (at + 120, at + 180),
        (at, at - 1),
        (0, u64::MAX),
    ] {
        assert_eq!(given(iat, exp), Err(TicketError::Time), "{iat} {exp}");
    }
    assert_eq!(after(&json!({"nbf": at + 120})), Err(TicketError::Time));
}

#[test]
fn only_an_es256_token_of_a_loaded_key_is_taken() {
    let now = SystemTime::now();
    let (keys, all) = (keys(), claims(now));
    let with = |header: Value| keys.verify(&signed(&header, &all, &key(7)), now).map(drop);
    assert_eq!(with(json!({"alg": "ES256", "kid": KID})), Ok(()));
    for header in [
        json!({"alg": "none", "kid": KID}),
        json!({"alg": "HS256", "kid": KID}),
        json!({"alg": "ES256"}),
        json!({"alg": "ES256", "kid": KID, "typ": "at+jwt"}),
        json!({"alg": "ES256", "kid": KID, "crit": ["exp"]}),
        json!(["ES256", KID]),
    ] {
        assert_eq!(with(header.clone()), Err(TicketError::Form), "{header}");
    }
    let unknown = json!({"alg": "ES256", "kid": "k2"});
    assert_eq!(with(unknown), Err(TicketError::UnknownKey));

    let header = json!({"alg": "ES256", "kid": KID});
    let other = signed(&header, &all, &key(8));
    assert_eq!(keys.verify(&other, now), Err(TicketError::Signature));
    let good = signed(&header, &all, &key(7));
    let parts: Vec<&str> = good.split('.').collect();
    let edited = token(&changed(all.clone(), &json!({"right": "run"})));
    let edited: Vec<&str> = edited.split('.').collect();
    let swapped = format!("{}.{}.{}", parts[0], edited[1], parts[2]);
    assert_eq!(keys.verify(&swapped, now), Err(TicketError::Signature));
    for broken in [
        String::new(),
        "a.b".into(),
        "a.b.c".into(),
        format!("{good}.x"),
        format!("{good}="),
        format!("{}.{}.", parts[0], parts[1]),
        "a".repeat(5_000),
    ] {
        assert_eq!(keys.verify(&broken, now), Err(TicketError::Form));
    }
}

#[tokio::test]
async fn an_unknown_key_asks_for_the_list_again() {
    let now = SystemTime::now();
    let keys = TicketKeys::new();
    let ticket = token(&claims(now));
    assert_eq!(keys.verify(&ticket, now), Err(TicketError::NoKeys));
    tokio::time::timeout(Duration::from_secs(5), keys.reload_wanted())
        .await
        .expect("a reload is asked for");

    let weak = json!({"kty": "RSA", "kid": "rsa", "n": "AQAB", "e": "AQAB"});
    let mut no_point = listed("odd", &key(9));
    no_point["x"] = json!("AAAA");
    let list: KeyList =
        serde_json::from_value(json!({"keys": [weak, no_point, listed(KID, &key(7))]}))
            .expect("a key list");
    assert_eq!(keys.replace(&list), ["rsa", "odd"]);
    assert!(keys.verify(&ticket, now).is_ok());

    // A key that left the list signs nothing any more.
    let next: KeyList =
        serde_json::from_value(json!({"keys": [listed("k2", &key(8))]})).expect("a key list");
    assert!(keys.replace(&next).is_empty());
    assert_eq!(keys.verify(&ticket, now), Err(TicketError::UnknownKey));
}
