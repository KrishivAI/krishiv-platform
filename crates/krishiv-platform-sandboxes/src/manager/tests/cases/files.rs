// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The files of a task: in before its command starts, and kept once the command has ended.

use krishiv_platform_api::sandboxes::{
    HomePath, InputFile, MAX_FILE_COUNT, MAX_FILES, MAX_RESULT, MAX_RESULT_COUNT, ResultFile,
};
use krishiv_sandbox_protocol::FileName;

use super::*;

type Files = BTreeMap<HomePath, InputFile>;

fn files(paths: &[&str]) -> Result<Files, Box<dyn Error>> {
    paths
        .iter()
        .map(|path| Ok((path.parse()?, InputFile(path.as_bytes().to_vec()))))
        .collect()
}

pub(super) fn result(path: &str, name: &str) -> Result<ResultFile, Box<dyn Error>> {
    Ok(ResultFile {
        path: path.parse()?,
        name: name.parse()?,
        max_size: 4,
    })
}

/// The command ends by itself, and a manager looks.
async fn end(bench: &Bench, manager: &Manager) -> TestResult {
    let ended = bench.now();
    {
        let mut state = bench.world.state();
        state.status.state = UserState::Ended;
        state.status.end = Some(End::Exited(1));
        state.status.ended_at_ms = Some(ended.as_millisecond());
    }
    bench.advance(10);
    pass(manager).await?;
    Ok(())
}

#[tokio::test]
async fn the_files_are_in_before_the_command_starts_each_of_them_once() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().lose_file = Some("b/c");
    let mut request = bench.task();
    request.files = files(&["a", "b/c", "d"])?;
    bench.start(&manager, request).await?;
    let state = bench.world.state();
    assert_eq!(
        state.said,
        [
            "bootstrap",
            "put a",
            "put b/c",
            // The try after the lost one goes on where that one ended.
            "bootstrap",
            "control",
            "put b/c",
            "put d",
            "deadline",
            "files token",
        ]
    );
    assert_eq!(state.home.get("b/c").map(Vec::as_slice), Some(&b"b/c"[..]));
    assert!(state.specs.iter().all(|spec| spec.manager_files));
    Ok(())
}

/// The owner can lose the access while the sandbox is made.
#[tokio::test]
async fn no_file_goes_in_for_an_owner_who_may_no_longer_run_it() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().identity = Some(IdentityError::Refused);
    let mut request = bench.task();
    request.files = files(&["a"])?;
    let key = request.key();
    manager.create(request).await?;
    bench.until(&manager, key, SandboxState::Stopping).await?;
    assert_eq!(bench.world.said(), ["bootstrap"]);
    assert!(bench.world.state().home.is_empty());
    bench.advance(61);
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.stop, Some(StopReason::Admin));
    Ok(())
}

#[tokio::test]
async fn what_a_task_left_is_kept_before_its_sandbox_goes() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let mut request = bench.task();
    request.results = vec![
        result("target/lost.json", "lost.json")?,
        result("none", "none")?,
        result("large", "large")?,
        result("refused", "refused")?,
        result("target/run.json", "run.json")?,
        result("empty", "empty")?,
    ];
    let key = bench.start(&manager, request).await?;
    bench.world.said();
    {
        let mut state = bench.world.state();
        assert!(state.specs.iter().all(|spec| spec.manager_files));
        for (path, content) in [
            ("target/lost.json", "l"),
            ("large", "12345"),
            ("refused", "r"),
            ("target/run.json", "1234"),
            ("empty", ""),
            ("other", "o"),
        ] {
            state.home.insert(path.to_owned(), content.into());
        }
        state.lose_file = Some("target/lost.json");
        state.keep_fails = Some("refused");
        state
            .destroy_errors
            .push_back(SandboxError::Unavailable { reason: "x".into() });
    }
    // Another manager than the one that took the request, as after a restart.
    let other = bench.manager();
    end(&bench, &other).await?;
    let kept = |names: &[(&str, &str)]| -> BTreeMap<String, Vec<u8>> {
        names
            .iter()
            .map(|(name, content)| (format!("load/{name}"), content.as_bytes().to_vec()))
            .collect()
    };
    assert_eq!(
        bench.world.state().kept,
        kept(&[("run.json", "1234"), ("empty", "")])
    );
    let view = other.get(key).await?;
    assert_ne!(view.state, SandboxState::Destroyed);
    assert_eq!(names(&view), ["run.json", "empty"]);

    // Two results were not kept, so the sandbox stays for another look, which asks for them again. Then it could not be
    // destroyed, and all of it is done once more. What is kept stays.
    bench
        .world
        .state()
        .home
        .insert("target/run.json".to_owned(), b"new".to_vec());
    assert_eq!(bench.world.state().destroy_errors.len(), 1);
    bench.advance(10);
    pass(&other).await?;
    assert_ne!(other.get(key).await?.state, SandboxState::Destroyed);
    assert!(bench.world.state().destroy_errors.is_empty());
    bench.advance(60);
    pass(&other).await?;
    let view = other.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.end, Some(End::Exited(1)));
    assert_eq!(class(&view), None);
    assert_eq!(
        bench.world.state().kept,
        kept(&[("run.json", "1234"), ("empty", ""), ("lost.json", "l")])
    );
    assert_eq!(names(&view), ["run.json", "empty", "lost.json"]);
    Ok(())
}

/// The manager that started it was gone before it saw the agent ready, and the next one looks after the deadline.
/// The agent may answer that look and no later one.
#[tokio::test]
async fn a_command_that_ended_in_time_keeps_its_end_though_its_start_was_never_seen() -> TestResult
{
    for last_status in [false, true] {
        let bench = Bench::new().await?;
        let manager = bench.manager();
        let mut request = bench.task();
        request.results = vec![result("a", "a")?];
        let key = request.key();
        bench.world.state().agent_hangs = true;
        manager.create(request).await?;
        bench.until(&manager, key, SandboxState::Starting).await?;
        let ended = bench.now();
        let control = manager.0.parts.control_key.credential(key.id);
        {
            let mut state = bench.world.state();
            state.agent_hangs = false;
            state.last_status = last_status;
            // Its agent took the files, and the answer was lost.
            let control = control.expose().to_owned();
            state.taken.insert(channel(key.id), control);
            state.home.insert("a".to_owned(), b"a".to_vec());
            state.status.state = UserState::Ended;
            state.status.end = Some(End::Exited(1));
            state.status.ended_at_ms = Some(ended.as_millisecond());
        }
        drop(manager);
        let next = bench.manager();
        bench.advance(601);
        pass(&next).await?;
        bench.advance(10);
        pass(&next).await?;
        let view = next.get(key).await?;
        assert_eq!(
            (view.end, view.stop, names(&view)),
            (Some(End::Exited(1)), None, vec!["a"]),
            "{last_status}"
        );
    }
    Ok(())
}

/// Every try shares the time for the results: a look that comes after it does not ask for them again, however late it
/// is. Only after a manager that was cut short does the next one have the whole time.
#[tokio::test]
async fn a_result_is_not_asked_for_again_once_the_time_for_it_is_over() -> TestResult {
    for (late, cut_short) in [(35, false), (71, false), (61, true)] {
        let bench = Bench::new().await?;
        let manager = bench.manager();
        let mut request = bench.task();
        request.results = vec![result("a", "a")?];
        let key = bench.start(&manager, request).await?;
        {
            let mut state = bench.world.state();
            state.home.insert("a".to_owned(), b"a".to_vec());
            state.keep_fails = Some("a");
        }
        end(&bench, &manager).await?;
        assert_ne!(manager.get(key).await?.state, SandboxState::Destroyed);
        bench.world.state().keep_fails = None;
        bench.world.said();
        if cut_short {
            bench.advance(10);
            let claim = store::claim(&manager.0.parts.store, Uuid::now_v7(), bench.now()).await?;
            assert!(claim.is_some());
        }
        bench.advance(late);
        pass(&manager).await?;
        let view = manager.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed);
        let kept: &[&str] = if cut_short { &["a"] } else { &[] };
        assert_eq!(names(&view), kept, "{late}");
        let asked = bench.world.said().contains(&"get a".to_owned());
        assert_eq!(asked, cut_short, "{late}");
    }
    Ok(())
}

fn names(view: &SandboxView) -> Vec<&str> {
    view.results.iter().map(FileName::as_str).collect()
}

/// The store has the file, but nobody heard so in time. The sandbox ends without it, and its caller is not told of it.
#[tokio::test]
async fn a_result_whose_write_ran_out_of_time_is_not_named() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let mut request = bench.task();
    request.results = vec![result("a", "a")?, result("late", "late")?];
    let key = bench.start(&manager, request).await?;
    {
        let mut state = bench.world.state();
        state.home.insert("a".to_owned(), b"a".to_vec());
        state.home.insert("late".to_owned(), b"l".to_vec());
        state.keep_hangs = Some("late");
    }
    end(&bench, &manager).await?;
    bench.advance(10);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert!(bench.world.state().kept.contains_key("load/late"));
    assert_eq!(names(&view), ["a"]);
    Ok(())
}

/// Only the row tells a result from a file whose write came too late, and both stay as long as the run's logs.
#[tokio::test]
async fn the_sweep_keeps_the_names_of_results_as_long_as_the_logs_of_their_run() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager_with(endpoints());
    // The two requests that leave results, and one that left none.
    let mut of_run = bench.task();
    of_run.results = vec![result("a", "a")?];
    let mut of_route = bench.task();
    of_route.results = vec![result("a", "a")?];
    of_route.requested_by = RequestedBy::Route {
        attempt: TaskAttempt {
            task: "dbt".into(),
            ..attempt()
        },
        routes: [ComputeRoute::SparkConnect].into(),
        packages: false,
    };
    let mut none = bench.task();
    none.results = vec![result("none", "none")?];
    none.requested_by = RequestedBy::Run {
        job: attempt().job,
        run: attempt().run,
        task: "none".into(),
        repair_pass: 0,
        attempt: 1,
    };
    let mut keys = Vec::new();
    for request in [of_run, of_route, none] {
        let run = match &request.requested_by {
            RequestedBy::Run { run, .. } => *run,
            RequestedBy::Route { attempt, .. } => attempt.run,
            _ => return Err("a request of no run".into()),
        };
        add_run(&bench, run).await?;
        let running = bench.world.state().status.clone();
        let key = bench.start(&manager, request).await?;
        bench
            .world
            .state()
            .home
            .insert("a".to_owned(), b"a".to_vec());
        end(&bench, &manager).await?;
        assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
        bench.world.state().status = running;
        keys.push(key);
    }
    let [of_run, of_route, none] = keys[..] else {
        return Err("three sandboxes".into());
    };
    bench.advance(400 * 24 * 3600);
    manager.0.sweep().await;
    assert_eq!(names(&manager.get(of_run).await?), ["a"]);
    assert_eq!(names(&manager.get(of_route).await?), ["a"]);
    let error = refused(manager.get(none).await)?;
    assert_eq!(error.code(), ErrorCode::NotFound);

    let mut admin = bench.db.connect_admin().await?;
    sqlx::query("UPDATE runs SET logs_removed_at = now()")
        .execute(&mut admin)
        .await?;
    manager.0.sweep().await;
    for key in [of_run, of_route] {
        let error = refused(manager.get(key).await)?;
        assert_eq!(error.code(), ErrorCode::NotFound);
    }
    Ok(())
}

/// A run whose logs are there; the same one again is no error.
async fn add_run(bench: &Bench, run: RunId) -> TestResult {
    let mut admin = bench.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal) \
         VALUES ($1, $2, $3, $3, 'j', $3, 'queued', 'manual', $3) ON CONFLICT DO NOTHING",
    )
    .bind(bench.org.as_uuid())
    .bind(bench.workspace.as_uuid())
    .bind(run.as_uuid())
    .execute(&mut admin)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_task_that_was_stopped_leaves_nothing() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let mut request = bench.task();
    request.results = vec![result("a", "a")?];
    let key = bench.start(&manager, request).await?;
    {
        let mut state = bench.world.state();
        state.home.insert("a".to_owned(), b"a".to_vec());
        state.status.end = Some(End::Signalled(15));
    }
    manager.stop(key, StopReason::Owner).await?;
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    assert!(bench.world.state().kept.is_empty());
    assert!(!bench.world.said().contains(&"get a".to_owned()));
    Ok(())
}

#[tokio::test]
async fn an_install_with_no_place_for_results_ends_its_tasks_all_the_same() -> TestResult {
    let bench = Bench::new().await?;
    let manager = Manager::new(Parts {
        results: None,
        ..bench.parts(Vec::new())
    });
    let mut request = bench.task();
    request.results = vec![result("a", "a")?];
    let key = bench.start(&manager, request).await?;
    end(&bench, &manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    assert!(!bench.world.said().contains(&"get a".to_owned()));
    Ok(())
}

#[tokio::test]
async fn files_and_results_out_of_bounds_write_no_row() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let many = |count: usize| -> Vec<String> { (0..count).map(|n| format!("f{n}")).collect() };
    let paths = many(MAX_FILE_COUNT + 1);
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let half = InputFile(vec![0; MAX_FILES / 2 + 1]);
    let sized = |max_size: u64, count: usize| -> Result<Vec<_>, Box<dyn Error>> {
        many(count)
            .iter()
            .map(|name| {
                Ok(ResultFile {
                    max_size,
                    ..result(name, name)?
                })
            })
            .collect()
    };
    let mut cases = Vec::new();
    for other in [bench.session(), bench.ingest(&[])] {
        cases.push((
            "files",
            CreateSandbox {
                files: files(&["a"])?,
                ..other.clone()
            },
        ));
        cases.push((
            "results",
            CreateSandbox {
                results: vec![result("a", "a")?],
                ..other
            },
        ));
    }
    for files in [
        files(&paths)?,
        files(&["a", "a.b", "a/b"])?,
        BTreeMap::from([("a".parse()?, half.clone()), ("b".parse()?, half)]),
    ] {
        cases.push((
            "files",
            CreateSandbox {
                files,
                ..bench.task()
            },
        ));
    }
    for results in [
        sized(1, MAX_RESULT_COUNT + 1)?,
        sized(0, 1)?,
        sized(MAX_RESULT + 1, 1)?,
        sized(MAX_RESULT, 3)?,
        vec![result("a", "same")?, result("b", "same")?],
    ] {
        cases.push((
            "results",
            CreateSandbox {
                results,
                ..bench.task()
            },
        ));
    }
    for (n, (field, request)) in cases.into_iter().enumerate() {
        let key = request.key();
        let error = refused(manager.create(request).await).map_err(|e| format!("{n}: {e}"))?;
        assert_eq!(error.code(), ErrorCode::InvalidRequest, "{n}");
        assert!(format!("{error:?}").contains(field), "{n}: {error:?}");
        assert!(store::get(&bench.db.store, &key).await?.is_none(), "{n}");
    }

    // The most of each is taken.
    let mut request = bench.task();
    request.files = files(&paths[..MAX_FILE_COUNT])?;
    request.results = sized(MAX_RESULT, 2)?;
    bench.start(&manager, request).await?;
    Ok(())
}
