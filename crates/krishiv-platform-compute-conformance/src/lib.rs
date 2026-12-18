// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backend conformance suite (last bullet): a new backend is accepted when it passes.
//!
//! [`lifecycle`] runs one member through validate, create (twice), start (twice: still one process), ready, list, token renewal (the token alone)
//! and trust rotation on the running member (to a second [`TrustMaterial`], read back through [`Inspect`]), the graceful stop
//! ([`ComputeBackend::signal_stop`]: answers within the grace, waiting for no end; `Ok` again once nothing runs; `NotFound` after the delete; a
//! backend without one refuses with [`BackendError::NotSupported`]), stop (twice; the member has ended when `stop` answers), delete (twice), a
//! `create` whose answer was lost removed by [`ComputeBackend::delete_member`] (twice) and checks what `observe` and `list` say after each step;
//! it answers the backend's [`BackendCaps`] as its report. A backend without start and stop is checked for observe and list only, and its `start`
//! must refuse with [`BackendError::NotSupported`]. [`survival`] runs the orphan, lost `platformd` and crash steps on a backend that starts and
//! stops members.

use std::future::Future;
use std::time::{Duration, Instant};

use krishiv_platform_compute_backend::{
    BackendCaps, BackendError, BackendRef, ComputeBackend, InstallId, MemberSpec, Observed,
    ObservedState, TrustMaterial,
};

/// How the suite waits between two `observe` calls while a member starts or stops.
pub trait Pause: Sync {
    /// Wait once.
    fn pause(&self) -> impl Future<Output = ()> + Send;
    /// A start was refused with the retryable `error` and is tried again. The suite passes when a later try works,
    /// so the caller says it here: a backend whose first start always fails must not pass without a word.
    fn start_refused(&self, step: &'static str, error: &BackendError);
}

/// Ends a member's process from outside the backend, as a crash or an out-of-memory kill does.
pub trait Crash: Sync {
    /// Crash the member of `r` once.
    fn crash(&self, r: &BackendRef) -> impl Future<Output = ()> + Send;
}

/// Reads what a member holds from outside the backend's calls, for the steps whose failure is silent in
/// production (a member serving an old certificate, a second process for one member).
pub trait Inspect: Sync {
    /// The trust material the member of `r` holds now (for `local`: its identity directory's files).
    fn trust(&self, r: &BackendRef) -> impl Future<Output = Option<TrustMaterial>> + Send;
    /// An identity of the member's running process (a pid, a container id), `None` when none runs.
    fn process(&self, r: &BackendRef) -> impl Future<Output = Option<String>> + Send;
}

/// Where the suite failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConformanceFailure {
    /// A call failed.
    #[error("{step}: {error}")]
    Call {
        /// The step.
        step: &'static str,
        /// The backend's error.
        error: BackendError,
    },
    /// A call answered, but not as the spec says.
    #[error("{step}: {what}")]
    Wrong {
        /// The step.
        step: &'static str,
        /// What was wrong.
        what: String,
    },
}

fn call<T>(step: &'static str, r: Result<T, BackendError>) -> Result<T, ConformanceFailure> {
    r.map_err(|error| ConformanceFailure::Call { step, error })
}

fn check(
    step: &'static str,
    ok: bool,
    what: impl FnOnce() -> String,
) -> Result<(), ConformanceFailure> {
    if ok {
        Ok(())
    } else {
        Err(ConformanceFailure::Wrong { step, what: what() })
    }
}

async fn wait_for<B: ComputeBackend, P: Pause>(
    step: &'static str,
    backend: &B,
    r: &BackendRef,
    pause: &P,
    attempts: u32,
    done: impl Fn(&Observed) -> bool,
) -> Result<Observed, ConformanceFailure> {
    let mut last = None;
    for _ in 0..attempts.max(1) {
        let seen = call(step, backend.observe(r).await)?;
        if done(&seen) {
            return Ok(seen);
        }
        last = Some(seen.state);
        pause.pause().await;
    }
    Err(ConformanceFailure::Wrong {
        step,
        what: format!("still {last:?} after {attempts} observations"),
    })
}

async fn listed<B: ComputeBackend>(
    step: &'static str,
    backend: &B,
    install: &InstallId,
    spec: &MemberSpec,
) -> Result<Option<BackendRef>, ConformanceFailure> {
    let all = call(step, backend.list(install).await)?;
    let mine: Vec<_> = all
        .into_iter()
        .filter(|(m, _)| *m == spec.member_id)
        .collect();
    check(step, mine.len() <= 1, || {
        format!("member {} is listed {} times", spec.member_id, mine.len())
    })?;
    Ok(mine.into_iter().next().map(|(_, r)| r))
}

/// Starts the member of `r`. An error the backend calls retryable is tried again after a pause, as the caller's next
/// pass does: a host port another process took is one (Docker).
async fn start<B: ComputeBackend, P: Pause>(
    step: &'static str,
    backend: &B,
    r: &BackendRef,
    pause: &P,
    attempts: u32,
) -> Result<(), ConformanceFailure> {
    for _ in 1..attempts {
        match backend.start(r).await {
            Err(e) if e.is_retryable() => {
                pause.start_refused(step, &e);
                pause.pause().await;
            }
            answer => return call(step, answer),
        }
    }
    call(step, backend.start(r).await)
}

/// Checks that `found`, the reference `list` gave, names the object of `r`. A start may make the object again
/// under another reference while `r` stays good (Docker after a port clash), so two references are the same when
/// both see the same member at the same address in the same state.
async fn same_object<B: ComputeBackend>(
    step: &'static str,
    backend: &B,
    found: Option<BackendRef>,
    r: &BackendRef,
) -> Result<(), ConformanceFailure> {
    let same = match &found {
        Some(f) if f == r => true,
        Some(f) => {
            let of_found = call(step, backend.observe(f).await)?;
            let of_r = call(step, backend.observe(r).await)?;
            of_found.state != ObservedState::Absent
                && of_found.state == of_r.state
                && of_found.address == of_r.address
                && of_found.reported_member == of_r.reported_member
                && of_found.finished_at == of_r.finished_at
        }
        None => false,
    };
    check(step, same, || {
        format!("list gave {found:?}, not the object of {r:?}")
    })
}

/// One member's life on `backend` (see the module doc). `attempts` bounds each wait for a start or a stop, with
/// one `pause` between two observations; `rotated` is the trust material the rotation step hands over, and must
/// differ from `spec.trust`.
///
/// # Errors
/// The first step that failed or answered against the spec.
#[expect(
    clippy::too_many_arguments,
    reason = "the suite's inputs: the backend, the member, the rotation and the wait bounds"
)]
pub async fn lifecycle<B: ComputeBackend, P: Pause, I: Inspect>(
    backend: &B,
    install: &InstallId,
    spec: &MemberSpec,
    rotated: &TrustMaterial,
    grace: Duration,
    pause: &P,
    attempts: u32,
    inspect: &I,
) -> Result<BackendCaps, ConformanceFailure> {
    let caps = backend.capabilities();
    call("validate", backend.validate(spec).await)?;
    let r = call("create", backend.create(spec).await)?;
    let again = call("create again", backend.create(spec).await)?;
    check("create again", again == r, || {
        format!("a second create made {again:?}, not {r:?}")
    })?;

    check("rotation input", *rotated != spec.trust, || {
        "the rotation step needs trust material other than the spec's".to_owned()
    })?;
    check(
        "token renewal input",
        rotated.member_token != spec.trust.member_token,
        || "the token step needs a token other than the spec's".to_owned(),
    )?;
    if caps.start_stop {
        start("start", backend, &r, pause, attempts).await?;
    } else {
        let refused = backend.start(&r).await;
        check(
            "start refused",
            matches!(refused, Err(BackendError::NotSupported { .. })),
            || format!("a backend without start and stop answered {refused:?}"),
        )?;
    }
    let ready = wait_for("ready", backend, &r, pause, attempts, |o| {
        o.state == ObservedState::Running
    })
    .await?;
    check(
        "ready",
        ready.reported_member == Some(spec.member_id),
        || {
            format!(
                "the identity report names {:?}, not {}",
                ready.reported_member, spec.member_id
            )
        },
    )?;
    check("ready", ready.finished_at.is_none(), || {
        "a running member has an end time".to_owned()
    })?;
    let found = listed("list running", backend, install, spec).await?;
    same_object("list running", backend, found, &r).await?;

    if !caps.start_stop {
        return Ok(caps);
    }
    let process = inspect.process(&r).await;
    check("start again", process.is_some(), || {
        "a running member has no process".to_owned()
    })?;
    call("start again", backend.start(&r).await)?;
    let after = inspect.process(&r).await;
    check("start again", after == process, || {
        format!(
            "a second start of a running member changed its process from {process:?} to {after:?}"
        )
    })?;

    check(
        "trust before rotation",
        inspect.trust(&r).await.as_ref() == Some(&spec.trust),
        || "the member does not hold the spec's trust material".to_owned(),
    )?;
    // The token alone, as every renewal at half its life: the rest of the material stays.
    let renewed = TrustMaterial {
        member_token: rotated.member_token.clone(),
        ..spec.trust.clone()
    };
    for step in ["token renewal", "token renewal again"] {
        call(step, backend.renew_token(&r, &renewed.member_token).await)?;
    }
    check(
        "token renewal",
        inspect.trust(&r).await.as_ref() == Some(&renewed),
        || "the member does not hold the fresh token beside its old trust material".to_owned(),
    )?;
    let after = inspect.process(&r).await;
    check("token renewal", after == process, || {
        format!("a token renewal changed the process from {process:?} to {after:?}")
    })?;
    call("trust rotation", backend.update_trust(&r, rotated).await)?;
    call(
        "trust rotation again",
        backend.update_trust(&r, rotated).await,
    )?;
    check(
        "trust rotation",
        inspect.trust(&r).await.as_ref() == Some(rotated),
        || "the member does not hold the rotated trust material".to_owned(),
    )?;
    let still = call("trust rotation", backend.observe(&r).await)?;
    check(
        "trust rotation",
        still.state == ObservedState::Running,
        || format!("the member is {:?} after a rotation in place", still.state),
    )?;
    let after = inspect.process(&r).await;
    check("trust rotation", after == process, || {
        format!("a rotation in place changed the process from {process:?} to {after:?}")
    })?;

    let graceful = signal_running(backend, &r, grace).await?;
    call("stop", backend.stop(&r, grace).await)?;
    // `stop` answers only once the member has ended: the pass reads an `Ok` kill as "due now", so a backend that
    // answers before the end would make the loop spin until it does.
    let ended = call("stopped", backend.observe(&r).await)?;
    check("stopped", !ended.state.is_alive(), || {
        format!("the first observation after stop saw {:?}", ended.state)
    })?;
    check("stopped", ended.finished_at.is_some(), || {
        "an ended member has no end time".to_owned()
    })?;
    call("stop again", backend.stop(&r, grace).await)?;
    let again = call("stop again", backend.observe(&r).await)?;
    check(
        "stop again",
        !again.state.is_alive() && again.finished_at == ended.finished_at,
        || {
            format!(
                "a second stop left {:?} ended at {:?}, not ended at {:?}",
                again.state, again.finished_at, ended.finished_at
            )
        },
    )?;
    let gone = inspect.process(&r).await;
    check("stop again", gone.is_none(), || {
        format!("a stopped member still has the process {gone:?}")
    })?;
    if graceful {
        call("signal stopped", backend.signal_stop(&r).await)?;
    }

    call("delete", backend.delete(&r).await)?;
    call("delete again", backend.delete(&r).await)?;
    // `delete` by the reference removes the object on its own, before `delete_member` is checked.
    absent("deleted", "list deleted", backend, install, spec, &r).await?;
    // A `create` whose answer was lost: the member id alone removes it (`delete_member`), and again when
    // nothing is left; `observe` and `list` below see neither object.
    let lost = call("create, answer lost", backend.create(spec).await)?;
    call(
        "delete member",
        backend.delete_member(&spec.member_id).await,
    )?;
    call(
        "delete member again",
        backend.delete_member(&spec.member_id).await,
    )?;
    absent(
        "deleted by member",
        "list deleted by member",
        backend,
        install,
        spec,
        &lost,
    )
    .await?;
    if graceful {
        let after = backend.signal_stop(&r).await;
        check(
            "signal deleted",
            matches!(after, Err(BackendError::NotFound(_))),
            || format!("the graceful stop of a deleted member answered {after:?}, not NotFound"),
        )?;
    }
    Ok(caps)
}

/// `observe` sees `r` absent (or not found) and `list` no longer lists the member.
async fn absent<B: ComputeBackend>(
    step: &'static str,
    list_step: &'static str,
    backend: &B,
    install: &InstallId,
    spec: &MemberSpec,
    r: &BackendRef,
) -> Result<(), ConformanceFailure> {
    match backend.observe(r).await {
        Ok(o) => check(step, o.state == ObservedState::Absent, || {
            format!("observe saw {:?}", o.state)
        })?,
        Err(BackendError::NotFound(_)) => {}
        Err(error) => return Err(ConformanceFailure::Call { step, error }),
    }
    let gone = listed(list_step, backend, install, spec).await?;
    check(list_step, gone.is_none(), || {
        format!("a deleted member is still listed as {gone:?}")
    })
}

/// The graceful stop of the running member: delivered (`true`) within `grace`, since a pass never waits out a
/// drain, or refused as not supported (`false`: the member is killed at the grace's end).
async fn signal_running<B: ComputeBackend>(
    backend: &B,
    r: &BackendRef,
    grace: Duration,
) -> Result<bool, ConformanceFailure> {
    let asked = Instant::now();
    let answer = backend.signal_stop(r).await;
    let took = asked.elapsed();
    let graceful = match answer {
        Ok(()) => true,
        Err(BackendError::NotSupported { .. }) => false,
        Err(error) => {
            return Err(ConformanceFailure::Call {
                step: "signal stop",
                error,
            });
        }
    };
    check("signal stop", took < grace, || {
        format!(
            "the graceful stop took {took:?}, the grace is {grace:?}: it must not wait for the end"
        )
    })?;
    Ok(graceful)
}

/// The steps that need more than one backend value (see the module doc), on a backend with start and stop:
///
/// 1. **Orphan**: an object created and never started is listed, so the sweep can find it.
/// 2. **Lost `platformd`**: after `first` is dropped, a backend from `make` lists the running member, under a
///    reference to the same object, and observes it; where the backend declares `survives_platformd_restart` the member is still
///    running with its identity report. The new backend stops it (no longer its child).
/// 3. **Crash**: a second member crashed from outside is seen ended, with an end time, and stays listed until
///    deleted.
///
/// `spec` and `second` must name two members.
///
/// # Errors
/// The first step that failed or answered against the spec.
#[expect(
    clippy::too_many_arguments,
    reason = "the suite's inputs: two backends, two members, the crash and the wait bounds"
)]
pub async fn survival<B: ComputeBackend, P: Pause, K: Crash>(
    first: B,
    make: impl FnOnce() -> B,
    install: &InstallId,
    spec: &MemberSpec,
    second: &MemberSpec,
    grace: Duration,
    pause: &P,
    attempts: u32,
    crasher: &K,
) -> Result<(), ConformanceFailure> {
    let caps = first.capabilities();
    check("survival", caps.start_stop, || {
        "the survival steps need a backend with start and stop".to_owned()
    })?;
    let r = call("orphan create", first.create(spec).await)?;
    let found = listed("orphan list", &first, install, spec).await?;
    check("orphan list", found.as_ref() == Some(&r), || {
        format!("an object created and not started is listed as {found:?}, not {r:?}")
    })?;
    start("start", &first, &r, pause, attempts).await?;
    wait_for("ready", &first, &r, pause, attempts, |o| {
        o.state == ObservedState::Running
    })
    .await?;

    drop(first);
    let next = make();
    let found = listed("restart list", &next, install, spec).await?;
    same_object("restart list", &next, found, &r).await?;
    let seen = call("restart observe", next.observe(&r).await)?;
    check(
        "restart observe",
        seen.state != ObservedState::Absent,
        || "after a restart the member's object is absent".to_owned(),
    )?;
    if caps.survives_platformd_restart {
        check(
            "restart observe",
            seen.state == ObservedState::Running && seen.reported_member == Some(spec.member_id),
            || {
                format!(
                    "a backend that survives restarts sees {:?} named {:?}",
                    seen.state, seen.reported_member
                )
            },
        )?;
    }
    call("restart stop", next.stop(&r, grace).await)?;
    wait_for("restart stopped", &next, &r, pause, attempts, |o| {
        !o.state.is_alive()
    })
    .await?;
    call("restart delete", next.delete(&r).await)?;

    let c = call("crash create", next.create(second).await)?;
    start("crash start", &next, &c, pause, attempts).await?;
    wait_for("crash ready", &next, &c, pause, attempts, |o| {
        o.state == ObservedState::Running
    })
    .await?;
    crasher.crash(&c).await;
    let ended = wait_for("crashed", &next, &c, pause, attempts, |o| {
        !o.state.is_alive()
    })
    .await?;
    check("crashed", ended.finished_at.is_some(), || {
        "a crashed member has no end time".to_owned()
    })?;
    let still = listed("crashed list", &next, install, second).await?;
    same_object("crashed list", &next, still, &c).await?;
    call("crashed delete", next.delete(&c).await)?;
    let gone = listed("crashed deleted", &next, install, second).await?;
    check("crashed deleted", gone.is_none(), || {
        format!("a deleted member is still listed as {gone:?}")
    })
}
