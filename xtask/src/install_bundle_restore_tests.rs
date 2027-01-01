// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-host restore`, run by sh against the stubs of the install bundle tests.

use super::*;

const BACKUP: &str = "0197a3f0-5c1e-7d22-9b7e-3f6f0a1b2c3d";
const RESTORED: &str = "krishiv_restore_0197a3f05c1e7d229b7e3f6f0a1b2c3d";

/// A machine with an install, its database and a kit; its `restore` is answered with the folder's name.
struct Restoring {
    m: Machine,
    kit: String,
}

impl Restoring {
    fn new(tag: &str) -> Self {
        let m = Machine::new(tag);
        with_secrets(&m);
        ok(std::fs::create_dir_all(m.stub.join("db")));
        m.set("db/krishiv", "the old one");
        let kit = m.base.join("kit");
        ok(std::fs::write(&kit, "the kit"));
        let kit = kit.display().to_string();
        Self { m, kit }
    }

    /// `restore <words>` with `input` on its standard input.
    fn run(&self, words: &[&str], input: &str) -> Output {
        use std::io::Write as _;
        let mut child = ok(Command::new("sh")
            .arg(self.m.installed_cli())
            .arg("restore")
            .args(words)
            .env_clear()
            .env("PATH", &self.m.bin)
            .env("HOME", &self.m.home)
            .env("STUB", &self.m.stub)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn());
        if let Some(mut stdin) = child.stdin.take() {
            // A command that refuses reads nothing.
            let _ = stdin.write_all(input.as_bytes());
        }
        ok(child.wait_with_output())
    }

    fn restore(&self) -> Output {
        self.run(&[BACKUP, "--kit", &self.kit], "krishiv\n")
    }

    fn databases(&self) -> Vec<String> {
        let mut names: Vec<_> = ok(std::fs::read_dir(self.m.stub.join("db")))
            .map(|e| ok(e).file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// What the database now called `krishiv` is: the one from before has text in it.
    fn is_restored(&self) -> bool {
        read(&self.m.stub.join("db/krishiv")).is_empty()
    }

    fn state(&self) -> PathBuf {
        self.m.dir().join(".restore")
    }
}

#[test]
fn a_dry_run_and_a_restore_without_the_yes_change_nothing() {
    let r = Restoring::new("rst-dry");
    let folder = format!("s3://b/krishiv/backup/{BACKUP}/");
    let o = r.run(&[&folder, "--dry-run", "--kit", &r.kit], "");
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(stdout(&o), "did prepare\n");
    assert_eq!(
        r.m.log("restore.log"),
        format!("prepare {RESTORED} {folder} --dry-run\n")
    );
    assert_eq!(r.m.log("kit_seen"), "the kit");
    for answer in ["", "yes\n"] {
        let o = r.run(&[BACKUP, "--kit", &r.kit], answer);
        assert_eq!(code(&o), 1);
        assert!(stderr(&o).contains("was not changed"), "{}", stderr(&o));
    }
    r.m.set("restore_fails", "prepare");
    let o = r.restore();
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).contains("prepare refused"), "{}", stderr(&o));
    assert_eq!(r.databases(), ["krishiv"]);
    assert!(!r.is_restored() && !r.state().exists());
    assert!(!r.m.log("docker.log").contains(" stop "));
}

#[test]
fn a_restore_takes_the_id_as_the_api_writes_it() {
    const TYPED: &str = "bkp_01jyht1z0y7mh9pzhzdw51pb1x";
    let r = Restoring::new("rst-typed");
    let o = r.run(&[TYPED, "--kit", &r.kit, "--dry-run"], "");
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let database = format!("krishiv_restore_{}", TYPED.replace('_', ""));
    assert_eq!(
        r.m.log("restore.log"),
        format!("prepare {database} {TYPED} --dry-run\n")
    );
    for wrong in ["bkp_01jy", "tbl_01jyht1z0y7mh9pzhzdw51pb1x"] {
        let o = r.run(&[wrong, "--kit", &r.kit, "--dry-run"], "");
        assert_eq!(code(&o), 1, "{wrong}");
        assert!(stderr(&o).contains("no backup's id"), "{}", stderr(&o));
    }
}

#[test]
fn a_restore_swaps_the_databases_and_holds_until_the_release() {
    let r = Restoring::new("rst-full");
    let o = r.run(&[BACKUP, "--kit", &r.kit, "--keep-tokens"], "krishiv\n");
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(stderr(&o).contains("works again"), "{}", stderr(&o));
    let names = r.databases();
    assert!(r.is_restored() && names.len() == 2, "{names:?}");
    assert!(names[1].starts_with("krishiv_before_"), "{names:?}");
    assert_eq!(
        r.m.log("restore.log"),
        format!("prepare {RESTORED} {BACKUP} --keep-tokens\nauthority {BACKUP}\ncheck-files\n")
    );
    // Stopped before the names change, started after the files are checked.
    let docker = r.m.log("docker.log");
    let at = |what: &str| {
        docker
            .find(what)
            .unwrap_or_else(|| unreachable!("{what}: {docker}"))
    };
    assert!(at(" stop platformd backup-worker") < at("psql -q -At -v ON_ERROR_STOP=1 -1"));
    assert!(at("psql -q -At -v ON_ERROR_STOP=1 -1") < at(" authority "));
    assert!(
        docker.trim_end().ends_with(" up -d --wait --quiet-pull"),
        "{docker}"
    );

    // Held: no second restore on top, and the other commands are passed on.
    let o = r.restore();
    assert_eq!(code(&o), 1);
    assert!(
        stderr(&o).contains("held after a restore"),
        "{}",
        stderr(&o)
    );
    assert_eq!(code(&r.run(&["accept", "a-table"], "")), 0);
    r.m.set("restore_fails", "release");
    assert_eq!(code(&r.run(&["release"], "")), 1);
    assert!(r.state().exists());
    ok(std::fs::remove_file(r.m.stub.join("restore_fails")));
    let o = r.run(&["release"], "");
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(stdout(&o).contains(&names[1]), "{}", stdout(&o));
    assert!(!r.state().exists());
    let o = r.run(&["--undo"], "");
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).contains("no restore to undo"), "{}", stderr(&o));
}

#[test]
fn a_restore_that_stopped_half_way_goes_on_or_is_undone() {
    for (tag, file, text) in [
        ("rename", "rename_fails", ""),
        ("authority", "restore_fails", "authority"),
        ("files", "restore_fails", "check-files"),
    ] {
        for undo in [false, true] {
            let r = Restoring::new(&format!("rst-{tag}-{undo}"));
            r.m.set(file, text);
            let o = r.restore();
            assert_eq!(code(&o), 1, "{tag}");
            assert!(stderr(&o).contains("not finished"), "{tag}: {}", stderr(&o));
            // Half a restore is not started, not released, and not mixed with another one.
            assert_eq!(code(&r.m.cli(&["start"], &[])), 1, "{tag}");
            assert_eq!(code(&r.run(&["release"], "")), 1, "{tag}");
            let other = BACKUP.replace('0', "1");
            assert_eq!(
                code(&r.run(&[&other, "--kit", &r.kit], "krishiv\n")),
                1,
                "{tag}"
            );
            ok(std::fs::remove_file(r.m.stub.join(file)));
            // Only `prepare` compares the kit with the backup, and it does not run again.
            let kit = format!("{}.other", r.kit);
            ok(std::fs::write(&kit, "another kit"));
            let o = r.run(&[BACKUP, "--kit", &kit], "krishiv\n");
            assert_eq!(code(&o), 1, "{tag}");
            assert!(stderr(&o).contains("begun with"), "{tag}: {}", stderr(&o));
            let o = if undo {
                r.run(&["--undo"], "")
            } else {
                r.restore()
            };
            assert_eq!(code(&o), 0, "{tag} {undo}: {}", stderr(&o));
            assert_eq!(r.is_restored(), !undo, "{tag}");
            assert_eq!(r.state().exists(), !undo, "{tag}");
            assert_eq!(
                r.m.log("restore.log").matches("prepare").count(),
                1,
                "{tag}"
            );
            assert_eq!(code(&r.m.cli(&["start"], &[])), 0, "{tag}");
        }
    }
}

/// The names go into SQL that the database's superuser runs.
#[test]
fn a_state_file_with_other_database_names_changes_nothing() {
    let r = Restoring::new("rst-names");
    r.m.set("rename_fails", "");
    assert_eq!(code(&r.restore()), 1);
    ok(std::fs::remove_file(r.m.stub.join("rename_fails")));
    let good = read(&r.state());
    let before = r.databases();
    let sql = r.m.log("docker.log").matches(" psql ").count();
    for (field, value) in [
        ("new", "postgres"),
        ("new", "krishiv_restore_"),
        ("new", "krishiv_restore_a\"; DROP DATABASE krishiv; --"),
        ("old", "krishiv"),
        ("old", "krishiv_before_1\"x"),
    ] {
        let bad: String = good
            .lines()
            .map(|line| match line.split_once('=') {
                Some((name, _)) if name == field => format!("{field}={value}\n"),
                _ => format!("{line}\n"),
            })
            .collect();
        assert_ne!(bad, good);
        ok(std::fs::write(r.state(), bad));
        for o in [r.restore(), r.run(&["--undo"], "")] {
            assert_eq!(code(&o), 1, "{value}");
            assert!(
                stderr(&o).contains("does not name the two databases"),
                "{value}: {}",
                stderr(&o)
            );
        }
    }
    assert_eq!(r.databases(), before);
    assert_eq!(r.m.log("docker.log").matches(" psql ").count(), sql);
    ok(std::fs::write(r.state(), good));
    let o = r.restore();
    assert_eq!(code(&o), 0, "{}", stderr(&o));
}

#[test]
fn a_restore_without_the_tool_that_compares_kits_is_refused() {
    let r = Restoring::new("rst-cksum");
    ok(std::fs::remove_file(r.m.bin.join("cksum")));
    let o = r.restore();
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).contains("cksum is needed"), "{}", stderr(&o));
    assert!(!r.is_restored() && !r.state().exists());
}

#[test]
fn an_undo_is_refused_after_the_release_and_keeps_the_restored_database() {
    let r = Restoring::new("rst-undo");
    assert_eq!(code(&r.restore()), 0);
    // Released past this script: the state file is still there.
    r.m.set("held", "released");
    let o = r.run(&["--undo"], "");
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).contains("nothing was changed"), "{}", stderr(&o));
    assert!(r.is_restored());
    ok(std::fs::remove_file(r.m.stub.join("held")));
    // Stopped after the names were put back: the next run does the rest.
    r.m.set("restore_fails", "authority");
    assert_eq!(code(&r.run(&["--undo"], "")), 1);
    // The hold is read once more after the platform stopped.
    let docker = r.m.log("docker.log");
    assert!(
        docker.rfind(" stop platformd backup-worker") < docker.rfind(" restore restore held"),
        "{docker}"
    );
    ok(std::fs::remove_file(r.m.stub.join("restore_fails")));
    let o = r.run(&["--undo"], "");
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(!r.is_restored() && !r.state().exists());
    let names = r.databases();
    assert!(
        names.len() == 2 && names[1].starts_with("krishiv_undone_"),
        "{names:?}"
    );
}

#[test]
fn an_undo_without_the_database_from_before_changes_nothing() {
    let r = Restoring::new("rst-gone");
    assert_eq!(code(&r.restore()), 0);
    for name in r.databases() {
        if name != "krishiv" {
            ok(std::fs::remove_file(r.m.stub.join("db").join(name)));
        }
    }
    let o = r.run(&["--undo"], "");
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).contains("is not there"), "{}", stderr(&o));
    assert!(r.is_restored() && r.state().exists());
    assert!(!r.m.log("restore.log").contains("authority --undo"));
    // The restored one can still be kept.
    let o = r.run(&["release"], "");
    assert_eq!(code(&o), 0, "{}", stderr(&o));
}

#[test]
fn restore_refuses_words_it_does_not_know() {
    let r = Restoring::new("rst-usage");
    for words in [
        &[][..],
        &[BACKUP],
        &[BACKUP, "--kit"],
        &[BACKUP, "--kit", "k", "--force"],
        &["--undo", "x"],
        &["accept"],
        &["release", "now"],
        &["pipelines", "x"],
        &["start-pipelines"],
        &["start-pipelines", "--every"],
        &["start-pipelines", "--all", "--yes"],
        &["start-pipelines", "p", "--old-runs-stopped", "q"],
    ] {
        assert_eq!(code(&r.run(words, "")), 64, "{words:?}");
    }
    for backup in ["x", "../0197a3f0", "0197a3f0-5c1e-7d22-9b7e-3f6f0a1b2c3d';"] {
        assert_eq!(code(&r.run(&[backup, "--kit", &r.kit], "")), 1, "{backup}");
    }
    assert_eq!(r.m.log("docker.log"), "");
}

/// The words go to platformd as they were typed, and so does a start without the confirmation, which platformd refuses.
#[test]
fn the_pipelines_words_reach_platformd() {
    let r = Restoring::new("rst-pipelines");
    let all: [&[&str]; 4] = [
        &["pipelines"],
        &["start-pipelines", "--all"],
        &["start-pipelines", "--all", "--old-runs-stopped"],
        &["start-pipelines", "p", "--old-runs-stopped"],
    ];
    let mut expected = String::new();
    for words in all {
        assert_eq!(code(&r.run(words, "")), 0, "{words:?}");
        expected.push_str(&words.join(" "));
        expected.push('\n');
    }
    assert_eq!(r.m.log("restore.log"), expected);
}

/// The restore container has the owner's URL and the files, no port, and starts only by its profile.
#[test]
fn the_restore_service_is_a_one_off_with_the_files_of_platformd() {
    let b = render_repo(&release(&digest('e')));
    let restore = compose_service(&b.compose, "restore").join("\n");
    let platformd = compose_service(&b.compose, "platformd").join("\n");
    for never in ["ports:", "restart:", "_APP_URL", "backup_worker_key"] {
        assert!(!restore.contains(never), "{never} in {restore}");
    }
    assert!(restore.contains("profiles: [\"restore\"]"), "{restore}");
    // It must look at the files that `serve` writes.
    for same in [
        "KRISHIV_STORAGE_ROOT:",
        "KRISHIV_AUTHORITY_DIR:",
        "KRISHIV_OBJECT_STORE_URL:",
        "KRISHIV_OBJECT_STORE_BUCKET:",
        "- krishiv-platformd:",
    ] {
        let line = |service: &str| {
            service
                .lines()
                .find(|l| l.trim().starts_with(same))
                .map(str::to_owned)
        };
        assert!(line(&restore).is_some(), "{same}");
        assert_eq!(line(&restore), line(&platformd), "{same}");
    }
}
