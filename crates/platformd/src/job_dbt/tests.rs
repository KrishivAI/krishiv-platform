// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
#![expect(clippy::unwrap_used, reason = "tests")]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_catalog::volumes::route::Files;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_identity::signer::WORKSPACE_TOKEN_LIFE;
use krishiv_platform_jobs::dbt::{EXIT_NO_DBT, EXIT_PACKAGES, EXIT_PROJECT, MAX_TIMEOUT};
use krishiv_platform_jobs::scheduler::AttemptKey;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::job_volumes::tests::{Owned, put, volume};

const SECRET: &str = "the-token-of-this-run";

fn dbt(project: &str) -> DbtDefinition {
    serde_json::from_value(json!({
        "project": project,
        "command": "build",
        "select": "tag:daily  it's $(id)",
        "target_schema": "marts",
        "vars": {"day": "{{ run.date }}"},
    }))
    .unwrap()
}

fn request(v: &Owned, run_as: Uuid, dbt: DbtDefinition) -> LaunchRequest {
    LaunchRequest {
        org_id: v.org,
        workspace_id: v.ws,
        attempt: AttemptKey {
            run_id: Uuid::new_v4(),
            task_key: "models".to_owned(),
            repair_pass: 0,
            attempt: 1,
        },
        compute_id: Uuid::new_v4(),
        run_as,
        work: TaskWork::Dbt(dbt),
        parameters: BTreeMap::from([("run.date".to_owned(), "2026-12-31".to_owned())]),
        time_left: Duration::from_secs(60),
    }
}

fn over(v: &Owned, root: &Path) -> DbtLaunch {
    let store = &v.db.store;
    DbtLaunch {
        store: store.clone(),
        volumes: JobVolumes::new(store.clone()),
        files: Some(TaskFiles::Folder(Files::new(
            store.clone(),
            Arc::new(FolderBackend::new(root)),
            Arc::new(RoleCheck::new(store.clone())),
        ))),
    }
}

fn unpacked(body: &[u8]) -> BTreeMap<String, String> {
    let line = body.iter().position(|b| *b == b'\n').unwrap();
    let index: Vec<(String, usize)> = serde_json::from_slice(&body[..line]).unwrap();
    let mut rest = &body[line + 1..];
    let files = index
        .into_iter()
        .map(|(path, size)| {
            let (text, after) = rest.split_at(size);
            rest = after;
            (path, String::from_utf8(text.to_vec()).unwrap())
        })
        .collect();
    assert!(rest.is_empty());
    files
}

#[test]
fn a_task_lives_no_longer_than_its_token() {
    assert_eq!(MAX_TIMEOUT, WORKSPACE_TOKEN_LIFE);
}

#[tokio::test]
async fn the_project_is_read_as_the_run_as_identity_without_what_dbt_wrote() {
    let v = volume().await.unwrap();
    let root = tempfile::tempdir().unwrap();
    let long = format!("etl/models/{}/a.sql", "x".repeat(150));
    put(
        &v,
        root.path(),
        &[
            ("etl/dbt_project.yml", b"name: shop"),
            ("etl/models/target/orders.sql", b"select 1"),
            (&long, b"select 2"),
            ("etl/dbt_packages/utils/dbt_project.yml", b"name: utils"),
            ("etl/profiles.yml", b"password: hunter2"),
            ("etl/target/manifest.json", b"{}"),
            ("etl/logs/dbt.log", b"old"),
            ("etl2/other.sql", b"select 3"),
        ],
    )
    .await
    .unwrap();
    let launch = over(&v, root.path());

    let made = launch
        .launch(&request(&v, v.owner, dbt("/Volumes/c/s/v/etl")))
        .await
        .unwrap();
    let file = |name: &str| &made.files[&name.parse::<HomePath>().unwrap()].0;
    assert_eq!(
        unpacked(file("project.pack")),
        BTreeMap::from([
            ("dbt_project.yml".to_owned(), "name: shop".to_owned()),
            ("models/target/orders.sql".to_owned(), "select 1".to_owned()),
            (
                long.strip_prefix("etl/").unwrap().to_owned(),
                "select 2".to_owned()
            ),
            (
                "dbt_packages/utils/dbt_project.yml".to_owned(),
                "name: utils".to_owned()
            ),
        ])
    );
    let run: Value = serde_json::from_slice(file("run.json")).unwrap();
    assert_eq!(run["schema"], "marts");
    let arguments: Vec<&str> = run["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(arguments[..2], ["build", "--select=tag:daily  it's $(id)"]);
    assert!(arguments.contains(&r#"--vars={"day":"2026-12-31"}"#));
    assert_eq!(made.command.unwrap(), ["python3", "run_dbt.py"]);
    assert_eq!(made.env[TASK], "models");
    // Nothing of the volume is mounted, so nothing can be written to it, and no secret is passed.
    assert!(made.mounts.is_empty() && made.secret_files.is_empty());
    assert_eq!(made.results.len(), 1);

    let mut tx = v.db.store.workspace(v.org, v.ws).await.unwrap();
    let read: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_records WHERE action = 'file.download' AND outcome = 'allowed'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(read, 4);
}

#[tokio::test]
async fn a_project_that_cannot_run_is_refused_with_the_reason() {
    let v = volume().await.unwrap();
    let root = tempfile::tempdir().unwrap();
    put(
        &v,
        root.path(),
        &[
            ("etl/dbt_project.yml", b"name: shop"),
            ("bare/models/a.sql", b"select 1"),
        ],
    )
    .await
    .unwrap();
    let launch = over(&v, root.path());
    let storeless = DbtLaunch::new(&v.db.store, None);
    let there = "/Volumes/c/s/v/etl";
    let mut unset = dbt(there);
    unset.vars = serde_json::from_value(json!({"day": "{{ no.such }}"})).unwrap();
    let cases = [
        (
            &launch,
            v.outsider,
            dbt(there),
            Some(PROJECT_INVALID),
            "may not read it",
        ),
        (
            &launch,
            v.owner,
            dbt("/Volumes/c/s/v/no"),
            Some(PROJECT_INVALID),
            "has no dbt_project.yml",
        ),
        (
            &launch,
            v.owner,
            dbt("/Volumes/c/s/v/bare"),
            Some(PROJECT_INVALID),
            "has no dbt_project.yml",
        ),
        (
            &launch,
            v.owner,
            dbt("/Volumes/c/s/w/etl"),
            Some(PROJECT_INVALID),
            "has no dbt_project.yml",
        ),
        (&launch, v.owner, unset, Some(ARGUMENT_REFUSED), "no.such"),
        (
            &storeless,
            v.owner,
            dbt(there),
            None,
            "no store for volumes",
        ),
    ];
    for (launch, run_as, dbt, class, says) in cases {
        let refused = launch.launch(&request(&v, run_as, dbt)).await.unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidRequest);
        assert!(refused.message().contains(says), "{}", refused.message());
        if class.is_some() {
            assert_eq!(refused.class(), class, "{}", refused.message());
        }
    }
}

#[test]
fn a_project_has_a_most_of_files_and_bytes() {
    let file = |path: String, size| File {
        path,
        file_id: Uuid::nil(),
        size,
        version_token: Uuid::nil(),
        head_object: String::new(),
        modified_at: jiff::Timestamp::UNIX_EPOCH,
        modified_by: None,
    };
    let large = i64::try_from(MAX_PROJECT_BYTES).unwrap();
    let of = |files| chosen(files, "", "/Volumes/c/s/v").map(|e| e.len());
    assert_eq!(of(vec![file("target/x".to_owned(), large)]).unwrap(), 0);
    assert!(of(vec![file("seeds/x.csv".to_owned(), large)]).is_err());
    let many = |n: usize| (0..n).map(|i| file(format!("m/{i}.sql"), 1)).collect();
    assert_eq!(of(many(MAX_PROJECT_FILES)).unwrap(), MAX_PROJECT_FILES);
    assert!(of(many(MAX_PROJECT_FILES + 1)).is_err());
}

/// A sandbox's home with a program in dbt's place, which writes down how it was started and then does `then`.
struct Home(TempDir);

impl Home {
    fn new(project: &[(&str, &str)], then: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let at = home.path();
        let files: Vec<_> = project
            .iter()
            .map(|(path, body)| ((*path).to_owned(), body.as_bytes().to_vec()))
            .collect();
        std::fs::write(at.join("project.pack"), packed(&files).unwrap()).unwrap();
        std::fs::write(at.join("run_dbt.py"), RUNNER).unwrap();
        let run = settings(
            &dbt("/Volumes/c/s/v/etl"),
            &BTreeMap::from([("run.date".to_owned(), "a\nb 'ü' \"$(id)\"".to_owned())]),
        )
        .unwrap();
        std::fs::write(at.join("run.json"), run).unwrap();
        for folder in ["identity", "bin"] {
            std::fs::create_dir(at.join(folder)).unwrap();
        }
        std::fs::write(at.join("identity/token"), format!("{SECRET}\n")).unwrap();
        let program = format!(
            "#!/usr/bin/env python3\n\
             import json, os, sys\n\
             from pathlib import Path\n\
             home = Path(os.environ['TEST_HOME'])\n\
             target = Path(os.environ['DBT_TARGET_PATH'])\n\
             token = os.environ.get('DBT_ENV_SECRET_KRISHIV_TOKEN')\n\
             verb = sys.argv[1]\n\
             with open(home / 'calls', 'a') as f:\n\
             \x20   f.write(json.dumps({{'args': sys.argv[1:], 'token': token}}) + '\\n')\n\
             {then}\n"
        );
        let fake = at.join("bin/dbt");
        std::fs::write(&fake, program).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(home)
    }

    fn run(&self) -> Output {
        let at = self.0.path();
        let path = std::env::var("PATH").unwrap();
        Command::new("python3")
            // Without the machine's own packages, which may have an adapter.
            .args(["-S", "run_dbt.py"])
            .current_dir(at)
            .env("PATH", format!("{}:{path}", at.join("bin").display()))
            .env("TEST_HOME", at)
            .env("PYTHONPATH", at.join("modules"))
            .env("SSL_CERT_FILE", at.join("identity/trust.pem"))
            .env("KRISHIV_FLIGHT_SQL_URI", "grpc://router.local:8444")
            .env(TASK, "models")
            .output()
            .unwrap()
    }

    fn calls(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.0.path().join("calls")).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn kept(&self) -> Option<String> {
        std::fs::read_to_string(self.0.path().join("run_results.json")).ok()
    }
}

const PROJECT: (&str, &str) = ("dbt_project.yml", "name: shop");

#[test]
fn the_runner_unpacks_every_file_as_it_is_and_none_outside_the_project() {
    let odd = "größe \"x\"\nname.sql";
    let home = Home::new(
        &[PROJECT, ("models/empty.sql", ""), (odd, "a\nb\n")],
        "assert Path('models/empty.sql').read_bytes() == b''\n\
         assert Path('größe \"x\"\\nname.sql').read_bytes() == b'a\\nb\\n'",
    );
    let ran = home.run();
    assert_eq!(ran.status.code(), Some(0), "{ran:?}");

    for path in ["../../calls", "/etc/krishiv-x", "models/../../out", "."] {
        let home = Home::new(&[PROJECT, (path, "x")], "");
        let ran = home.run();
        assert_eq!(ran.status.code(), Some(1), "{path}: {ran:?}");
        assert!(!home.0.path().join("calls").exists(), "{path}");
        assert!(!home.0.path().join("work/out").exists(), "{path}");
    }
}

#[test]
fn the_runner_gives_dbt_the_arguments_as_they_are_and_the_token_only_in_its_environment() {
    let home = Home::new(
        &[PROJECT, ("models/a.sql", "select 1")],
        "assert Path('models/a.sql').is_file()\n\
         (target / 'run_results.json').write_text('{\"results\": []}')\n\
         sys.exit(1)",
    );
    let ran = home.run();
    assert_eq!(ran.status.code(), Some(1), "{ran:?}");
    assert_eq!(home.kept().unwrap(), r#"{"results": []}"#);

    let calls = home.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["token"], SECRET);
    let args = calls[0]["args"].as_array().unwrap();
    assert_eq!(args[1], "--select=tag:daily  it's $(id)");
    let vars = args
        .iter()
        .find_map(|a| a.as_str().unwrap().strip_prefix("--vars="))
        .unwrap();
    let vars: Value = serde_json::from_str(vars).unwrap();
    assert_eq!(vars["day"], "a\nb 'ü' \"$(id)\"");
    assert!(!calls[0]["args"].to_string().contains(SECRET));

    let work = home.0.path().join("work");
    let profile = std::fs::read_to_string(work.join("profiles/profiles.yml")).unwrap();
    assert!(!profile.contains(SECRET));
    let profile: Value = serde_json::from_str(&profile).unwrap();
    let target = &profile["krishiv"]["outputs"]["krishiv"];
    assert_eq!(target["host"], "router.local");
    assert_eq!(target["port"], 8444);
    assert_eq!(target["tls"], true);
    assert_eq!(target["schema"], "marts");
    assert!(target.get("catalog").is_none());
    assert!(!work.join("project/profiles.yml").exists());
    let printed = [ran.stdout, ran.stderr].concat();
    assert!(!String::from_utf8(printed).unwrap().contains(SECRET));
}

#[test]
fn results_that_hold_the_token_are_not_kept() {
    let home = Home::new(
        &[PROJECT],
        "(target / 'run_results.json').write_text(json.dumps({'message': token}))",
    );
    let ran = home.run();
    assert_eq!(ran.status.code(), Some(0), "{ran:?}");
    assert!(home.kept().is_none());

    // Where two of the blocks it is read in meet.
    let home = Home::new(
        &[PROJECT],
        "(target / 'run_results.json').write_text('x' * ((1 << 20) - 3) + token)",
    );
    let ran = home.run();
    assert_eq!(ran.status.code(), Some(0), "{ran:?}");
    assert!(home.kept().is_none());
}

#[test]
fn results_that_cannot_be_kept_leave_dbts_end_as_it_is() {
    let printed = |ran: &Output| String::from_utf8(ran.stderr.clone()).unwrap();
    for (more, kept) in [(0, true), (1, false)] {
        let size = MAX_RESULTS + more;
        let home = Home::new(
            &[PROJECT],
            &format!("(target / 'run_results.json').write_bytes(b'x' * {size})"),
        );
        let ran = home.run();
        assert_eq!(ran.status.code(), Some(0), "{ran:?}");
        assert_eq!(home.kept().is_some(), kept, "{size}");
        assert_eq!(printed(&ran).contains("more than 10 MiB"), !kept);
    }

    // A folder in the copy's place: the copy fails, as on a full disk.
    for code in [0, 1] {
        let home = Home::new(
            &[PROJECT],
            &format!(
                "(target / 'run_results.json').write_text('{{}}')\n\
                 (home / 'run_results.json').mkdir()\n\
                 sys.exit({code})"
            ),
        );
        let ran = home.run();
        assert_eq!(ran.status.code(), Some(code), "{ran:?}");
        assert!(printed(&ran).contains("cannot be kept"), "{ran:?}");
        assert!(!home.0.path().join("work/target/run_results.part").exists());
    }
}

#[test]
fn packages_are_installed_without_the_token_unless_the_project_brings_them() {
    let named = ("packages.yml", "packages: []");
    let home = Home::new(&[PROJECT, named], "");
    assert_eq!(home.run().status.code(), Some(0));
    let calls = home.calls();
    assert_eq!(calls[0]["args"][0], "deps");
    assert_eq!(calls[0]["token"], Value::Null);
    assert_eq!(calls[1]["args"][0], "build");

    let home = Home::new(&[PROJECT, named], "sys.exit(2 if verb == 'deps' else 0)");
    assert_eq!(home.run().status.code(), Some(EXIT_PACKAGES));
    assert_eq!(home.calls().len(), 1);

    let brought = ("dbt_packages/utils/dbt_project.yml", "name: utils");
    let home = Home::new(&[PROJECT, named, brought], "");
    assert_eq!(home.run().status.code(), Some(0));
    assert_eq!(home.calls()[0]["args"][0], "build");
}

#[test]
fn a_project_dbt_cannot_read_and_an_image_without_dbt_have_their_own_ends() {
    let home = Home::new(&[PROJECT], "sys.exit(2)");
    assert_eq!(home.run().status.code(), Some(EXIT_NO_DBT));

    let home = Home::new(&[PROJECT], "sys.exit(2)");
    let adapter = home.0.path().join("modules/dbt/adapters/krishiv");
    std::fs::create_dir_all(&adapter).unwrap();
    std::fs::write(adapter.join("__init__.py"), "").unwrap();
    assert_eq!(home.run().status.code(), Some(EXIT_PROJECT));
}
