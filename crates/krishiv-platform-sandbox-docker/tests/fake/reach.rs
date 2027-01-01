// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether the sandboxes of an install of one person reach this machine's listeners.

use krishiv_platform_sandbox_docker::HostPorts;

use super::*;

pub(super) const REACHED: &str = "8080=connected 15002=connected\n";
pub(super) const DROPPED: &str = "8080=connected 15002=timeout\n";
const REFUSED: &str = "8080=refused 15002=connected\n";
const SECOND: Duration = Duration::from_secs(1);

/// The addresses the listeners were asked to open on.
pub(super) type Opened = Arc<Mutex<Vec<IpAddr>>>;

/// An engine and a config with a check of two listeners, whose dials print `prints`.
pub(super) fn at_home(prints: &str) -> (Fake, DockerConfig, Opened) {
    let fake = engine();
    {
        let mut state = fake.state();
        state.host = Some((0, "172.17.0.1      probe\n".to_owned()));
        state.info.pools = vec!["10.9.0.0/16".to_owned()];
    }
    say(&fake, prints);
    let opened = Opened::default();
    let mut config = config();
    let on = Arc::clone(&opened);
    config.host_ports = Some(HostPorts {
        ports: vec![8080, 15002],
        open: Arc::new(move |address| {
            on.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(address);
            Box::pin(async { Ok(()) })
        }),
    });
    (fake, config, opened)
}

fn say(fake: &Fake, prints: &str) {
    fake.state().dials = Some((0, prints.to_owned()));
}

#[track_caller]
fn unreachable_at<T: std::fmt::Debug>(got: Result<T, SandboxError>, part: &str) {
    let Err(SandboxError::HostUnreachable { reason }) = got else {
        unreachable!("{got:?}")
    };
    assert!(reason.contains(part), "{reason:?} does not say {part:?}");
    assert!(reason.contains("10.9.0.0/16"), "{reason:?}");
}

#[tokio::test]
async fn a_sandbox_is_made_when_the_listeners_are_reached() {
    let (fake, config, opened) = at_home(REACHED);
    let backend = open(&fake, &config).await;
    assert_eq!(backend.host_limit(), None);
    assert!(fake.is_empty(), "the check leaves nothing");
    let address: IpAddr = Ipv4Addr::new(172, 17, 0, 1).into();
    assert_eq!(*opened.lock().expect("a lock"), [address]);
    {
        let state = fake.state();
        let [learns, check] = state.created.as_slice() else {
            unreachable!("one to learn the address and one to dial")
        };
        assert_eq!(learns.argv, ["getent", "hosts", "probe"]);
        assert_eq!(learns.network.as_deref(), Some("bridge"));
        let agent = config.agent.display().to_string();
        assert_eq!(check.argv, [&agent, "dial", "probe", "8080", "15002"]);
        assert_eq!(check.network.as_ref(), Some(&check.name));
        assert!(!state.internal.contains(&check.name), "as a sandbox's own");
        for probe in [learns, check] {
            let [name] = probe.host_names.as_slice() else {
                unreachable!("one name")
            };
            assert_eq!((name.name.as_str(), name.address), ("probe", None));
        }
    }
    for _ in 0..2 {
        backend.create(&spec(&config)).await.expect("a sandbox");
    }
    assert_eq!(checks(&fake), 1, "no check for a create after a pass");
}

#[tokio::test]
async fn nothing_is_checked_unless_asked_and_never_with_the_proxy() {
    let fake = engine();
    let plain = config();
    let backend = open(&fake, &plain).await;
    backend.create(&spec(&plain)).await.expect("a sandbox");
    assert_eq!((checks(&fake), backend.host_limit()), (0, None));

    let (_, mut config, opened) = at_home(DROPPED);
    let (fake, with_proxy) = proxied();
    config.proxy = with_proxy.proxy;
    let backend = open(&fake, &config).await;
    backend.create(&spec(&config)).await.expect("a sandbox");
    assert_eq!((checks(&fake), backend.host_limit()), (0, None));
    assert!(opened.lock().expect("a lock").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_closed_firewall_stops_creates_until_it_is_opened() {
    for (prints, part) in [
        (DROPPED, "port 15002 of 172.17.0.1 (timeout)"),
        (REFUSED, "port 8080 of 172.17.0.1 (refused)"),
    ] {
        let (fake, config, _) = at_home(prints);
        let backend = open(&fake, &config).await;
        let limit = backend.host_limit().expect("a limit");
        assert!(limit.contains(part), "{limit:?}");
        unreachable_at(backend.create(&spec(&config)).await, part);
        assert_eq!(checks(&fake), 1, "the check just made answers");
        assert!(fake.is_empty());

        tokio::time::sleep(6 * SECOND).await;
        unreachable_at(backend.create(&spec(&config)).await, part);
        assert_eq!(checks(&fake), 2);

        say(&fake, REACHED);
        tokio::time::sleep(6 * SECOND).await;
        backend.create(&spec(&config)).await.expect("a sandbox");
        assert_eq!((checks(&fake), backend.host_limit()), (3, None));
    }
}

#[tokio::test(start_paused = true)]
async fn the_address_is_asked_for_again_after_a_failure() {
    let (fake, config, opened) = at_home(DROPPED);
    let backend = open(&fake, &config).await;
    fake.state().host = Some((0, "172.18.0.1 probe\n".to_owned()));
    say(&fake, REACHED);
    tokio::time::sleep(6 * SECOND).await;
    backend.create(&spec(&config)).await.expect("a sandbox");
    let to = |third| IpAddr::V4(Ipv4Addr::new(172, third, 0, 1));
    assert_eq!(*opened.lock().expect("a lock"), [to(17), to(18)]);
}

#[tokio::test(start_paused = true)]
async fn a_check_that_was_not_completed_closes_nothing_for_good() {
    let (fake, config, _) = at_home("8080=connected");
    let backend = open(&fake, &config).await;
    let limit = backend.host_limit().expect("a limit");
    assert!(limit.contains("no check has shown"), "{limit:?}");
    // Not at the instant of the first check, which would make it one that waited for that check.
    tokio::time::sleep(SECOND).await;
    let got = backend.create(&spec(&config)).await;
    assert!(matches!(got, Err(SandboxError::Unavailable { .. })));
    refused(got, "unclear answer");
    assert_eq!(checks(&fake), 2, "it waited and checked again");
    assert!(fake.is_empty());

    for (host, part) in [
        (Some((0, "nothing\n".to_owned())), "does not know"),
        (Some((2, String::new())), "failed"),
        (None, "did not end within 10 s"),
    ] {
        let (fake, config, _) = at_home(REACHED);
        fake.state().host = host;
        let backend = open(&fake, &config).await;
        tokio::time::sleep(SECOND).await;
        refused(backend.create(&spec(&config)).await, part);
        assert_eq!(checks(&fake), 0, "{part}");
        assert!(fake.is_empty(), "{part}");
    }

    let (fake, mut config, _) = at_home(REACHED);
    config.probe_image = None;
    let backend = open(&fake, &config).await;
    refused(backend.create(&spec(&config)).await, "no image is set");
}

#[tokio::test(start_paused = true)]
async fn creates_that_wait_for_one_check_share_its_answer() {
    let (fake, config, _) = at_home(DROPPED);
    let backend = open(&fake, &config).await;
    fake.state().dials = None;
    tokio::time::sleep(6 * SECOND).await;
    let (one, two) = (spec(&config), spec(&config));
    let began = tokio::time::Instant::now();
    let (first, second) = tokio::join!(backend.create(&one), backend.create(&two));
    for got in [first, second] {
        refused(got, "did not end within 10 s");
    }
    assert_eq!(checks(&fake), 2, "one at opening, one for both");
    assert!(began.elapsed() < 15 * SECOND);
}

#[tokio::test(start_paused = true)]
async fn the_listeners_are_dialled_again_while_they_are_reached() {
    let (fake, config, _) = at_home(REACHED);
    let backend = open(&fake, &config).await;
    let quarter = Duration::from_mins(15) + SECOND;

    // A check that says nothing leaves the last answer.
    say(&fake, "8080=error 15002=connected\n");
    tokio::time::sleep(quarter).await;
    assert_eq!((checks(&fake), backend.host_limit()), (2, None));
    backend.create(&spec(&config)).await.expect("a sandbox");

    say(&fake, DROPPED);
    tokio::time::sleep(quarter).await;
    assert_eq!(checks(&fake), 3);
    unreachable_at(backend.create(&spec(&config)).await, "port 15002");

    tokio::time::sleep(quarter).await;
    assert_eq!(checks(&fake), 3, "only a create checks after a failure");
}

#[tokio::test(start_paused = true)]
async fn a_check_never_takes_the_last_network_from_a_create() {
    let (fake, config, _) = at_home(REACHED);
    let backend = open(&fake, &config).await;
    {
        let mut state = fake.state();
        state.most_networks = Some(1);
        state.dials = None;
    }
    tokio::time::sleep(Duration::from_mins(15) + SECOND).await;
    assert_eq!(checks(&fake), 2);
    assert!(!fake.is_empty(), "the check goes on and holds the network");
    backend.create(&spec(&config)).await.expect("a sandbox");
    let got = backend.create(&spec(&config)).await;
    assert!(matches!(got, Err(SandboxError::LimitReached { .. })));
}

#[tokio::test(start_paused = true)]
async fn a_check_without_a_free_network_changes_nothing() {
    let (fake, config, _) = at_home(REACHED);
    fake.state().pools_used_up = true;
    let backend = open(&fake, &config).await;
    assert!(backend.host_limit().is_some());
    let got = backend.create(&spec(&config)).await;
    assert!(
        matches!(got, Err(SandboxError::LimitReached { .. })),
        "{got:?}"
    );
    fake.state().pools_used_up = false;
    backend.create(&spec(&config)).await.expect("a sandbox");
}

#[tokio::test]
async fn a_listener_that_is_not_open_is_named() {
    let (fake, mut config, _) = at_home(REACHED);
    let host = config.host_ports.as_mut().expect("ports");
    host.open = Arc::new(|address| {
        Box::pin(async move { Err(format!("the listener {address}:8080 is taken")) })
    });
    let backend = open(&fake, &config).await;
    let got = backend.create(&spec(&config)).await;
    assert!(matches!(got, Err(SandboxError::HostUnreachable { .. })));
    refused(got, "172.17.0.1:8080 is taken");
    assert_eq!(checks(&fake), 0, "nothing was dialled");
}
