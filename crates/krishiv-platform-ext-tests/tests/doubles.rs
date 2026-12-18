// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The suite on in-memory doubles: a bytes-AAD root with 200-byte `Wrapped`, a map-AAD root under
//! the `krishiv-aad` rule, the switched states, and a root that ignores its AAD and must fail.
#![expect(
    clippy::expect_used,
    reason = "a poisoned lock or a double that refuses its own wrap fails the test at once"
)]

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use krishiv_platform_ext::{
    Key32, MAP_AAD_KEY, RootKey, RootKeyError, RootKeyRef, Wrapped, map_aad_value,
};
use krishiv_platform_ext_tests::{SuiteFailure, Want, expect_root_error, root_key_suite};
use uuid::Uuid;

const OK: u8 = 0;
const REFUSED: u8 = 1;
const DOWN: u8 = 2;

/// How the caller side builds the map it sends (the map double only).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mapping {
    Rule,
    Extra,
    Missing,
}

/// One recorded wrap: the ref, the associated data as the provider received it, the wrapped bytes and the key.
type Entry<A> = (String, A, Vec<u8>, [u8; 32]);

/// A root that records each wrap: `unwrap` opens only the exact (ref, associated data, bytes) it made.
struct Table<A> {
    refs: [RootKeyRef; 2],
    entries: Mutex<Vec<Entry<A>>>,
    state: AtomicU8,
    check_aad: bool,
    mapping: Mutex<Mapping>,
}

trait Aad: Clone + PartialEq + Send {
    fn from_caller(aad: &[u8], mapping: Mapping) -> Self;
}

impl Aad for Vec<u8> {
    fn from_caller(aad: &[u8], _: Mapping) -> Self {
        aad.to_vec()
    }
}

impl Aad for BTreeMap<String, String> {
    fn from_caller(aad: &[u8], mapping: Mapping) -> Self {
        let mut map = BTreeMap::new();
        if mapping != Mapping::Missing {
            map.insert(MAP_AAD_KEY.to_owned(), map_aad_value(aad));
        }
        if mapping == Mapping::Extra {
            map.insert("tenant".to_owned(), "x".to_owned());
        }
        map
    }
}

impl<A: Aad> Table<A> {
    fn new(check_aad: bool) -> Self {
        Self {
            refs: [
                RootKeyRef::parse("double:rk_current").expect("ref"),
                RootKeyRef::parse("double:rk_old").expect("ref"),
            ],
            entries: Mutex::new(Vec::new()),
            state: AtomicU8::new(OK),
            check_aad,
            mapping: Mutex::new(Mapping::Rule),
        }
    }

    fn gate(&self, key_ref: &RootKeyRef) -> Result<(), RootKeyError> {
        match self.state.load(Ordering::SeqCst) {
            REFUSED => Err(RootKeyError::Refused {
                key_ref: key_ref.to_string(),
            }),
            DOWN => Err(RootKeyError::Unavailable {
                key_ref: key_ref.to_string(),
                reason: "down".into(),
            }),
            _ => Ok(()),
        }
    }

    fn mapping(&self) -> Mapping {
        *self.mapping.lock().expect("lock")
    }
}

impl<A: Aad + Sync> RootKey for Table<A> {
    fn current(&self, _organization: Uuid) -> RootKeyRef {
        self.refs[0].clone()
    }

    async fn wrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        key: &Key32,
    ) -> Result<Wrapped, RootKeyError> {
        self.gate(key_ref)?;
        let mut entries = self.entries.lock().expect("lock");
        let mut bytes = vec![0xA5; 200];
        bytes[..8].copy_from_slice(&(entries.len() as u64).to_be_bytes());
        // Always records the rule's mapping, as the provider would have received it from a correct caller.
        let stored = A::from_caller(aad, Mapping::Rule);
        entries.push((key_ref.to_string(), stored, bytes.clone(), *key.expose()));
        Ok(Wrapped::new(bytes))
    }

    async fn unwrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        wrapped: &Wrapped,
    ) -> Result<Key32, RootKeyError> {
        self.gate(key_ref)?;
        let sent = A::from_caller(aad, self.mapping());
        let entries = self.entries.lock().expect("lock");
        entries
            .iter()
            .find(|(r, a, b, _)| {
                r == key_ref.as_str() && b == wrapped.as_bytes() && (!self.check_aad || *a == sent)
            })
            .map(|(_, _, _, k)| Key32::from_bytes(*k))
            .ok_or_else(|| RootKeyError::NotOpened {
                key_ref: key_ref.to_string(),
            })
    }
}

fn org() -> Uuid {
    Uuid::new_v4()
}

#[tokio::test]
async fn bytes_root_with_200_byte_wrapped_passes() {
    let root = Table::<Vec<u8>>::new(true);
    let other = root.refs[1].clone();
    assert_eq!(root_key_suite(&root, org(), Some(&other)).await, Ok(()));
}

#[tokio::test]
async fn map_root_under_the_krishiv_aad_rule_passes() {
    let root = Table::<BTreeMap<String, String>>::new(true);
    assert_eq!(root_key_suite(&root, org(), None).await, Ok(()));
}

#[tokio::test]
async fn map_root_refuses_an_extra_or_a_missing_entry() {
    for mapping in [Mapping::Extra, Mapping::Missing] {
        let root = Table::<BTreeMap<String, String>>::new(true);
        let key_ref = root.current(org());
        let wrapped = root
            .wrap(&key_ref, b"aad", &Key32::from_bytes([1; 32]))
            .await
            .expect("wrap");
        *root.mapping.lock().expect("lock") = mapping;
        let got = root.unwrap(&key_ref, b"aad", &wrapped).await.err();
        assert!(
            matches!(got, Some(RootKeyError::NotOpened { .. })),
            "an altered map must not open"
        );
    }
}

#[tokio::test]
async fn a_root_that_ignores_its_aad_fails_the_suite() {
    let root = Table::<Vec<u8>>::new(false);
    let got = root_key_suite(&root, org(), None).await;
    assert_eq!(
        got,
        Err(SuiteFailure::Opened {
            step: "AAD changed"
        })
    );
}

#[tokio::test]
async fn switched_states_are_surfaced_as_such() {
    let root = Table::<Vec<u8>>::new(true);
    let organization = org();
    let key_ref = root.current(organization);
    let wrapped = root
        .wrap(&key_ref, b"aad", &Key32::from_bytes([2; 32]))
        .await
        .expect("wrap");

    root.state.store(REFUSED, Ordering::SeqCst);
    assert_eq!(
        expect_root_error(&root, organization, b"aad", &wrapped, Want::Refused).await,
        Ok(())
    );
    let wrong = expect_root_error(&root, organization, b"aad", &wrapped, Want::Unavailable).await;
    assert!(matches!(
        wrong,
        Err(SuiteFailure::WrongError {
            want: "Unavailable",
            ..
        })
    ));

    root.state.store(DOWN, Ordering::SeqCst);
    assert_eq!(
        expect_root_error(&root, organization, b"aad", &wrapped, Want::Unavailable).await,
        Ok(())
    );

    root.state.store(OK, Ordering::SeqCst);
    let open = expect_root_error(&root, organization, b"aad", &wrapped, Want::Refused).await;
    assert_eq!(
        open,
        Err(SuiteFailure::Opened {
            step: "wrap while switched"
        })
    );
    let back = root
        .unwrap(&key_ref, b"aad", &wrapped)
        .await
        .expect("restored");
    assert_eq!(back.expose(), &[2; 32]);
}

#[tokio::test]
async fn a_root_whose_wraps_repeat_fails_the_suite() {
    struct Same(Table<Vec<u8>>);
    impl RootKey for Same {
        fn current(&self, o: Uuid) -> RootKeyRef {
            self.0.current(o)
        }
        async fn wrap(&self, r: &RootKeyRef, a: &[u8], k: &Key32) -> Result<Wrapped, RootKeyError> {
            let mut entries = self.0.entries.lock().expect("lock");
            entries.push((r.to_string(), a.to_vec(), vec![7; 61], *k.expose()));
            Ok(Wrapped::new(vec![7; 61]))
        }
        async fn unwrap(
            &self,
            r: &RootKeyRef,
            a: &[u8],
            w: &Wrapped,
        ) -> Result<Key32, RootKeyError> {
            self.0.unwrap(r, a, w).await
        }
    }
    let got = root_key_suite(&Same(Table::new(true)), org(), None).await;
    assert_eq!(got, Err(SuiteFailure::Repeated));
}
