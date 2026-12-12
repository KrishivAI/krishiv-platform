# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""Tests of `agent.py`, the scripted agent (E1): it runs the repository's page against a fake machine, a fake
person and a fake MCP client, and stops at each kind of failed check.

Run: `python3 -m unittest discover -s deploy/onboarding` (standard library only).
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import stat
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

import agent
import check_page

PAGE = (Path(__file__).parent / "new.md").read_text(encoding="utf-8")
VERSION = "0.1.0"
SHA = "ab" * 32
D = f"~/.cache/krishiv/install-{VERSION}"
DOWNLOAD = f"mkdir -p {D} && curl -fsSL -o {D}/install.sh https://krishiv.ai/install/{VERSION}/install.sh"
HASH_LINUX = f'cd {D} && echo "{SHA}  install.sh" | sha256sum -c'
HASH_MAC = f'cd {D} && echo "{SHA}  install.sh" | shasum -a 256 -c'
INSTALL = f"sh {D}/install.sh --dir ~/krishiv"
REUSE = f"sh {D}/install.sh --dir ~/krishiv --reuse"
STATUS = "~/krishiv/krishiv status --json"
OPEN = "~/krishiv/krishiv setup --open"
CONSOLE = "http://localhost:9470"
MCP = "http://localhost:9470/w/default/mcp"


def status(**fields: Any) -> str:
    line = {"version": VERSION, "form": "compose", "ready": True, "reasons": [], "setup": "pending"}
    line.update(console=CONSOLE, mcp=MCP)
    line.update(fields)
    return json.dumps(line, separators=(",", ":")) + "\n"


class FakeShell:
    """Answers each command from a table; a list answers once per call, in order."""

    def __init__(self, answers: dict[str, Any]) -> None:
        self.answers = {command: list(a) if isinstance(a, list) else [a] for command, a in answers.items()}
        self.ran: list[str] = []

    def run(self, command: str) -> agent.Result:
        self.ran.append(command)
        queue = self.answers.get(command)
        if not queue:
            raise AssertionError(f"unexpected command: {command}")
        exit_code, stdout = queue.pop(0) if len(queue) > 1 else queue[0]
        return agent.Result(command, f"/work/{len(self.ran)}", exit_code, stdout, "")


class FakePerson:
    def __init__(self) -> None:
        self.actions: list[str] = []

    def act(self, action: str) -> None:
        self.actions.append(action)


class FakeMcp:
    def __init__(self, queries: list[dict[str, Any]] | None = None) -> None:
        self.calls: list[tuple[str, dict[str, Any]]] = []
        self.queries = queries or [{"result": {"rows": [["A", "F"], ["N", "F"], ["N", "O"], ["R", "F"]]}}]

    def call(self, tool: str, arguments: dict[str, Any]) -> dict[str, Any]:
        self.calls.append((tool, arguments))
        if tool == "server_status":
            return {"result": {"version": VERSION}}
        return self.queries.pop(0) if len(self.queries) > 1 else self.queries[0]


def machine(**overrides: Any) -> dict[str, Any]:
    """The answers of a machine where every step passes; `overrides` replace single commands."""
    answers: dict[str, Any] = {
        "docker version --format '{{.Server.Version}}'": (0, "27.3.1\n"),
        DOWNLOAD: (0, ""),
        HASH_LINUX: (0, "install.sh: OK\n"),
        HASH_MAC: (0, "install.sh: OK\n"),
        INSTALL: (0, "form: compose\nstart: healthy\n" + status()),
        STATUS: [(0, status()), (0, status(setup="done"))],
        OPEN: (0, "opened setup page\n"),
    }
    answers.update(overrides)
    return answers


def make(
    answers: dict[str, Any] | None = None,
    mcp: FakeMcp | None = None,
    os_label: str = "Linux",
    text: str = PAGE,
) -> tuple[agent.Agent, FakeShell, FakePerson, FakeMcp, list[dict[str, Any]], list[float]]:
    _, sha, plan = agent.prepare(text.encode(), VERSION, SHA, os_label)
    shell, person, client = FakeShell(answers or machine()), FakePerson(), mcp or FakeMcp()
    log: list[dict[str, Any]] = []
    slept: list[float] = []
    runner = agent.Agent(shell, person, client, VERSION, plan, log.append, sha_install=sha, sleep=slept.append)
    return runner, shell, person, client, log, slept


class Plan(unittest.TestCase):
    def test_the_page_splits_into_the_rules_segments(self) -> None:
        _, _, plan = agent.prepare(PAGE.encode(), VERSION, SHA, "Linux")
        got = [(s.step, s.index, s.runs) for s in plan.segments]
        self.assertEqual(
            got,
            [
                (1, 0, ["docker version --format '{{.Server.Version}}'"]),
                (2, 0, [DOWNLOAD, HASH_LINUX]),
                (2, 1, [INSTALL]),
                (3, 0, [STATUS]),
                (4, 0, [OPEN]),
                (4, 1, [STATUS]),
                (5, 0, []),
                (7, 0, []),
            ],
        )

    def test_macos_runs_its_own_hash_check(self) -> None:
        _, _, plan = agent.prepare(PAGE.encode(), VERSION, SHA, "macOS")
        self.assertEqual(plan.segments[1].runs, [DOWNLOAD, HASH_MAC])

    def test_a_page_failing_the_allowed_list_runs_nothing(self) -> None:
        bad = PAGE.replace("Run: `~/krishiv/krishiv status --json`", "Run: `rm -rf ~/krishiv`", 1)
        with self.assertRaisesRegex(agent.StepFailed, "allowed-list check, nothing ran"):
            agent.prepare(bad.encode(), VERSION, SHA, "Linux")

    def test_the_repository_page_needs_the_hash(self) -> None:
        with self.assertRaisesRegex(agent.StepFailed, "give --sha-install"):
            agent.prepare(PAGE.encode(), VERSION, None, "Linux")

    def test_a_served_page_carries_its_hash(self) -> None:
        served = PAGE.replace("<sha-install>", SHA).replace("<v>", VERSION)
        _, sha, _ = agent.prepare(served.encode(), VERSION, None, "Linux")
        self.assertEqual(sha, SHA)

    def test_a_served_page_with_another_hash_than_given_fails(self) -> None:
        served = PAGE.replace("<sha-install>", SHA).replace("<v>", VERSION)
        with self.assertRaisesRegex(agent.StepFailed, "not one install.sh hash"):
            agent.prepare(served.encode(), VERSION, "cd" * 32, "Linux")

    def test_a_check_the_agent_has_no_rule_for_fails(self) -> None:
        runner, shell, *_ = make()
        runner.plan.segments.append(agent.Segment(8, 0, [], 99))
        with self.assertRaisesRegex(agent.StepFailed, r"no rule for \[\(8, 0\)\]"):
            agent.run_page(runner)
        self.assertEqual(shell.ran, [])

    def test_a_rule_the_page_has_no_check_for_fails(self) -> None:
        runner, shell, *_ = make()
        runner.plan.segments = [s for s in runner.plan.segments if s.step != 3]
        with self.assertRaisesRegex(agent.StepFailed, r"not on the page \[\(3, 0\)\]"):
            agent.run_page(runner)
        self.assertEqual(shell.ran, [])

    def test_runs_with_no_check_fail(self) -> None:
        runner, *_ = make()
        runner.plan.segments.append(agent.Segment(8, 0, [STATUS], None))
        with self.assertRaisesRegex(agent.StepFailed, "step 8: runs with no `Check:`"):
            agent.run_page(runner)


class Run(unittest.TestCase):
    def test_every_step_passes(self) -> None:
        runner, shell, person, client, log, slept = make()
        agent.run_page(runner)
        self.assertEqual(
            shell.ran,
            ["docker version --format '{{.Server.Version}}'", DOWNLOAD, HASH_LINUX, INSTALL, STATUS, OPEN, STATUS],
        )
        self.assertEqual(person.actions, ["setup", "sample"])
        self.assertEqual([c[0] for c in client.calls], ["server_status", "run_query"])
        self.assertTrue(client.calls[1][1]["sql"].startswith("SELECT l_returnflag, l_linestatus"))
        self.assertEqual((runner.console, runner.mcp_address), (CONSOLE, MCP))
        self.assertEqual(slept, [])
        kinds = [entry["kind"] for entry in log]
        self.assertEqual(kinds.count("command"), 7)
        self.assertIn({"kind": "person", "step": 6, "action": "sample"}, log)

    def test_docker_older_than_24_stops_at_step_1(self) -> None:
        runner, shell, *_ = make(machine(**{"docker version --format '{{.Server.Version}}'": (0, "23.0.6\n")}))
        with self.assertRaisesRegex(agent.StepFailed, "step 1: Docker server '23.0.6'"):
            agent.run_page(runner)
        self.assertEqual(len(shell.ran), 1)

    def test_no_docker_stops_at_step_1(self) -> None:
        runner, *_ = make(machine(**{"docker version --format '{{.Server.Version}}'": (127, "")}))
        with self.assertRaisesRegex(agent.StepFailed, "step 1: .* exited 127"):
            agent.run_page(runner)

    def test_a_failed_download_stops_before_the_hash_check(self) -> None:
        runner, shell, *_ = make(machine(**{DOWNLOAD: (22, "")}))
        with self.assertRaisesRegex(agent.StepFailed, "step 2: .* exited 22"):
            agent.run_page(runner)
        self.assertNotIn(HASH_LINUX, shell.ran)

    def test_a_wrong_hash_never_runs_the_installer(self) -> None:
        runner, shell, *_ = make(machine(**{HASH_LINUX: (1, "install.sh: FAILED\n")}))
        with self.assertRaisesRegex(agent.StepFailed, "step 2"):
            agent.run_page(runner)
        self.assertNotIn(INSTALL, shell.ran)

    def test_a_hash_check_without_ok_never_runs_the_installer(self) -> None:
        runner, shell, *_ = make(machine(**{HASH_LINUX: (0, "install.sh: OKAY\n")}))
        with self.assertRaisesRegex(agent.StepFailed, "did not print `install.sh: OK`"):
            agent.run_page(runner)
        self.assertNotIn(INSTALL, shell.ran)

    def test_an_existing_install_is_kept_with_reuse(self) -> None:
        answers = machine(**{INSTALL: (3, ""), REUSE: (0, status())})
        runner, shell, *_ = make(answers)
        agent.run_page(runner)
        self.assertEqual(shell.ran[3:5], [INSTALL, REUSE])
        self.assertNotIn("--replace", " ".join(shell.ran))

    def test_a_failed_reuse_stops(self) -> None:
        runner, *_ = make(machine(**{INSTALL: (3, ""), REUSE: (5, "")}))
        with self.assertRaisesRegex(agent.StepFailed, "step 2: .*--reuse` exited 5"):
            agent.run_page(runner)

    def test_exit_3_without_the_reuse_command_on_the_page_stops(self) -> None:
        # Opus review of f9bd04717, nit: the guard that keeps an install only with the page's own command.
        runner, shell, *_ = make(machine(**{INSTALL: (3, ""), REUSE: (0, status())}))
        runner.plan.spans[2] = [span for span in runner.plan.spans[2] if span != REUSE]
        with self.assertRaisesRegex(agent.StepFailed, "step 2: exit 3, and the page does not name the `--reuse`"):
            agent.run_page(runner)
        self.assertNotIn(REUSE, shell.ran)

    def test_install_not_ready_stops(self) -> None:
        runner, *_ = make(machine(**{INSTALL: (0, status(ready=False))}))
        with self.assertRaisesRegex(agent.StepFailed, "step 2: the install is not ready"):
            agent.run_page(runner)

    def test_install_without_an_mcp_address_stops(self) -> None:
        runner, *_ = make(machine(**{INSTALL: (0, status(mcp=""))}))
        with self.assertRaisesRegex(agent.StepFailed, "names no `mcp` address"):
            agent.run_page(runner)

    def test_install_serving_no_mcp_stops_at_the_first_tool(self) -> None:
        none = status(mcp=None)
        answers = {INSTALL: (0, none), STATUS: [(0, none), (0, status(setup="done", mcp=None))]}
        runner, _, _, client, *_ = make(machine(**answers))
        with self.assertRaisesRegex(agent.StepFailed, r"step 5: the install serves no MCP"):
            agent.run_page(runner)
        self.assertIsNone(runner.mcp_address)
        self.assertEqual(client.calls, [])

    def test_install_whose_last_line_is_not_json_stops(self) -> None:
        runner, *_ = make(machine(**{INSTALL: (0, "start: healthy\n")}))
        with self.assertRaisesRegex(agent.StepFailed, "not one JSON object"):
            agent.run_page(runner)

    def test_another_version_fails_step_3(self) -> None:
        runner, *_ = make(machine(**{STATUS: (0, status(version="0.0.9"))}))
        with self.assertRaisesRegex(agent.StepFailed, "step 3: expected ready and version 0.1.0"):
            agent.run_page(runner)

    def test_setup_already_done_skips_the_person(self) -> None:
        answers = machine(**{OPEN: (0, "setup already done\n"), STATUS: [(0, status()), (0, status(setup="done"))]})
        runner, _, person, *_ = make(answers)
        agent.run_page(runner)
        self.assertEqual(person.actions, ["sample"])

    def test_each_other_opener_line_stops_step_4(self) -> None:
        for answer in [(4, "no browser found\n"), (1, "setup failed\n"), (0, "opened\n"), (0, "")]:
            with self.subTest(answer=answer):
                runner, _, person, *_ = make(machine(**{OPEN: answer}))
                with self.assertRaisesRegex(agent.StepFailed, "step 4: .*; stop"):
                    agent.run_page(runner)
                self.assertEqual(person.actions, [])

    def test_setup_pending_asks_the_person_to_finish(self) -> None:
        statuses = [(0, status()), (0, status()), (0, status(setup="done"))]
        runner, shell, person, *_ = make(machine(**{STATUS: statuses}))
        agent.run_page(runner)
        self.assertEqual(person.actions, ["setup", "finish setup", "sample"])
        self.assertEqual(shell.ran.count(STATUS), 3)

    def test_setup_pending_for_good_fails(self) -> None:
        runner, _, person, *_ = make(machine(**{STATUS: (0, status())}))
        with self.assertRaisesRegex(agent.StepFailed, "step 4: setup is not done"):
            agent.run_page(runner)
        self.assertEqual(person.actions.count("finish setup"), agent.SETUP_WAITS)

    def test_setup_unknown_fails_at_once(self) -> None:
        runner, _, person, *_ = make(machine(**{STATUS: [(0, status()), (1, status(setup="unknown"))]}))
        with self.assertRaisesRegex(agent.StepFailed, "step 4: setup is not done"):
            agent.run_page(runner)
        self.assertNotIn("finish setup", person.actions)

    def test_server_status_without_a_version_fails(self) -> None:
        client = FakeMcp()
        client.call = lambda tool, arguments: {"result": {}}  # type: ignore[method-assign]
        runner, *_ = make(mcp=client)
        with self.assertRaisesRegex(agent.StepFailed, "step 5: `server_status` gave no version"):
            agent.run_page(runner)

    def test_compute_starting_once_is_waited_out(self) -> None:
        starting = {"error": {"code": agent.COMPUTE_STARTING, "retry_after_seconds": 20}}
        rows = {"result": {"rows": [[1], [2], [3], [4]]}}
        runner, _, _, client, _, slept = make(mcp=FakeMcp([starting, rows]))
        agent.run_page(runner)
        self.assertEqual(slept, [20.0])
        self.assertEqual([c[0] for c in client.calls].count("run_query"), 2)

    def test_compute_starting_twice_fails(self) -> None:
        starting = {"error": {"code": agent.COMPUTE_STARTING, "retry_after_seconds": 5}}
        runner, *_ = make(mcp=FakeMcp([starting]))
        with self.assertRaisesRegex(agent.StepFailed, "step 7: `run_query` failed"):
            agent.run_page(runner)

    def test_compute_starting_with_a_wait_too_long_fails(self) -> None:
        for wait in [agent.MAX_RETRY_WAIT + 1, -1, "soon", None]:
            with self.subTest(wait=wait):
                starting = {"error": {"code": agent.COMPUTE_STARTING, "retry_after_seconds": wait}}
                runner, *_ = make(mcp=FakeMcp([starting]))
                with self.assertRaisesRegex(agent.StepFailed, "without a usable wait"):
                    agent.run_page(runner)

    def test_another_error_fails_step_7(self) -> None:
        runner, *_ = make(mcp=FakeMcp([{"error": {"code": "KRISHIV_MCP_STATEMENT_NOT_ALLOWED"}}]))
        with self.assertRaisesRegex(agent.StepFailed, "step 7: `run_query` failed"):
            agent.run_page(runner)

    def test_three_rows_fail_step_7(self) -> None:
        runner, *_ = make(mcp=FakeMcp([{"result": {"rows": [[1], [2], [3]]}}]))
        with self.assertRaisesRegex(agent.StepFailed, "step 7: the sample's answer has 4 rows"):
            agent.run_page(runner)

    def test_a_page_without_the_sample_query_fails_step_7(self) -> None:
        runner, *_ = make()
        runner.plan.spans[7] = [s for s in runner.plan.spans[7] if not agent.SAMPLE_QUERY.match(s)]
        with self.assertRaisesRegex(agent.StepFailed, "step 7: the page names 0 sample queries"):
            agent.run_page(runner)


class Machine(unittest.TestCase):
    """The real shell: a fresh folder per command and E2's display variables."""

    def test_each_command_runs_in_a_new_folder_with_the_baseline_variables(self) -> None:
        with tempfile.TemporaryDirectory() as work:
            env = {
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "SSH_TTY": "/dev/pts/9",
                "SSH_CONNECTION": "x",
                "WAYLAND_DISPLAY": "wayland-0",
                "DISPLAY": ":0",
            }
            shell = agent.LocalShell(Path(work), timeout=30, env=env)
            command = 'pwd; ls -A | wc -l; echo "$DISPLAY ${SSH_TTY-unset} ${SSH_CONNECTION-unset} ${WAYLAND_DISPLAY-unset}"; cd ..'
            first, second = shell.run(command), shell.run(command)
            for result in (first, second):
                lines = result.stdout.splitlines()
                self.assertEqual(result.exit, 0)
                self.assertEqual(Path(lines[0]).parent, Path(work).resolve())
                self.assertEqual(lines[1].strip(), "0")
                self.assertEqual(lines[2], f"{agent.DUMMY_DISPLAY} unset unset unset")
            self.assertNotEqual(first.cwd, second.cwd)

    def test_a_command_past_its_time_is_exit_124(self) -> None:
        with tempfile.TemporaryDirectory() as work:
            result = agent.LocalShell(Path(work), timeout=0.5).run("echo started; sleep 5")
            self.assertEqual(result.exit, 124)
            self.assertIn("timed out", result.stderr)

    @unittest.skipUnless(Path("/proc").is_dir(), "reads /proc (Linux)")
    def test_a_timed_out_command_stops_its_children(self) -> None:
        with tempfile.TemporaryDirectory() as work:
            pid_file = Path(work) / "child"
            # 2 s for the shell to start the child and write its pid before the kill (a loaded runner is slow).
            result = agent.LocalShell(Path(work), timeout=2).run(
                f"sleep 30 >/dev/null 2>&1 & echo $! > {pid_file}; wait"
            )
            self.assertEqual(result.exit, 124)
            self.assertTrue(gone(int(pid_file.read_text(encoding="utf-8"))))

    @unittest.skipUnless(Path("/proc").is_dir(), "reads /proc (Linux)")
    def test_an_interrupted_wait_stops_the_group_and_raises(self) -> None:
        real = subprocess.Popen.communicate
        calls: list[int] = []

        def interrupted(process: subprocess.Popen[bytes], *args: Any, **kwargs: Any) -> Any:
            if not calls:
                calls.append(1)
                deadline = time.monotonic() + 10
                while not written(pid_file) and time.monotonic() < deadline:
                    time.sleep(0.02)
                raise KeyboardInterrupt
            return real(process, *args, **kwargs)

        with tempfile.TemporaryDirectory() as work:
            pid_file = Path(work) / "child"
            with (
                mock.patch.object(subprocess.Popen, "communicate", autospec=True, side_effect=interrupted),
                self.assertRaises(KeyboardInterrupt),
            ):
                agent.LocalShell(Path(work), timeout=30).run(f"sleep 30 >/dev/null 2>&1 & echo $! > {pid_file}; wait")
            self.assertTrue(gone(int(pid_file.read_text(encoding="utf-8"))))

    def test_output_that_is_not_utf_8_is_read_with_replacements(self) -> None:
        with tempfile.TemporaryDirectory() as work:
            result = agent.LocalShell(Path(work), timeout=30).run("printf 'a\\377b'; printf '\\376' >&2")
            self.assertEqual((result.exit, result.stdout, result.stderr), (0, "a\ufffdb", "\ufffd"))


def written(path: Path) -> bool:
    """Whether the shell has written a whole line to `path` (it exists as soon as it is opened, still empty)."""
    return path.exists() and path.read_text(encoding="utf-8").endswith("\n")


def gone(pid: int, within: float = 10.0) -> bool:
    """Whether process `pid` ends (or is a zombie waiting for init) within `within` seconds."""
    deadline = time.monotonic() + within
    while time.monotonic() < deadline:
        try:
            state = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8").rsplit(")", 1)[1].split()[0]
        except (FileNotFoundError, ProcessLookupError):
            return True
        if state in ("Z", "X"):
            return True
        time.sleep(0.05)
    return False


def script(folder: Path, name: str, body: str) -> str:
    path = folder / name
    path.write_text("#!/bin/sh\n" + body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return str(path)


class CommandLine(unittest.TestCase):
    """`agent.py run` with program hooks, on a page whose commands are made harmless for the test."""

    def run_main(self, *argv: str) -> tuple[int, str]:
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            code = agent.main(list(argv))
        return code, err.getvalue()

    def test_a_refused_page_writes_a_transcript_with_its_hash_and_the_failure(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            page = folder / "new.md"
            page.write_text(PAGE.replace("## 8. Next", "## 9. Next"), encoding="utf-8")
            transcript = folder / "t.jsonl"
            code, err = self.run_main(
                "run",
                str(page),
                "--version",
                VERSION,
                "--sha-install",
                SHA,
                "--person",
                "true",
                "--mcp",
                "true",
                "--transcript",
                str(transcript),
                "--os",
                "linux",
            )
            self.assertEqual(code, 1)
            self.assertIn("nothing ran", err)
            entries = [json.loads(line) for line in transcript.read_text(encoding="utf-8").splitlines()]
            self.assertEqual(entries[0]["sha256"], check_page.page_hash(page.read_bytes()))
            self.assertEqual(entries[-1]["kind"], "failed")
            self.assertFalse(any(e["kind"] == "command" for e in entries))

    def test_hooks_are_programs_that_get_the_step_2_addresses(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            seen = folder / "seen"
            person = script(folder, "person", f'echo "person $1 $KRISHIV_CONSOLE" >> {seen}\n')
            mcp = script(
                folder,
                "mcp",
                f'echo "mcp $1 $KRISHIV_MCP" >> {seen}\n'
                'case $1 in server_status) echo \'{"result":{"version":"0.1.0"}}\' ;;\n'
                '*) echo \'{"result":{"rows":[[1],[2],[3],[4]]}}\' ;; esac\n',
            )
            runner, *_ = make()
            env = lambda: {**os.environ, "KRISHIV_CONSOLE": runner.console, "KRISHIV_MCP": runner.mcp_address or ""}
            runner.person = agent.ProgramPerson(person, env, 30)
            runner.mcp = agent.ProgramMcp(mcp, env, 30)
            agent.run_page(runner)
            self.assertEqual(
                seen.read_text(encoding="utf-8").splitlines(),
                [
                    f"person setup {CONSOLE}",
                    f"mcp server_status {MCP}",
                    f"person sample {CONSOLE}",
                    f"mcp run_query {MCP}",
                ],
            )

    def test_a_failing_hook_program_fails_the_step(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            runner, *_ = make()
            runner.person = agent.ProgramPerson(script(folder, "person", "exit 7\n"), lambda: dict(os.environ), 30)
            with self.assertRaisesRegex(agent.StepFailed, "the person's part `setup` exited 7"):
                agent.run_page(runner)
            runner, *_ = make()
            runner.mcp = agent.ProgramMcp(script(folder, "mcp", "echo not json\n"), lambda: dict(os.environ), 30)
            with self.assertRaisesRegex(agent.StepFailed, "the MCP client for `server_status` exited 0"):
                agent.run_page(runner)

    def test_a_stuck_hook_program_fails_the_step(self) -> None:
        # Opus review of 0a5999d4a, nit: a hook that hangs stops at `--timeout`, not at the CI job's limit.
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            runner, *_ = make()
            runner.person = agent.ProgramPerson(
                script(folder, "person", "exec sleep 30\n"), lambda: dict(os.environ), 0.2
            )
            with self.assertRaisesRegex(agent.StepFailed, r"the person's part `setup` took more than 0.2 s"):
                agent.run_page(runner)
            runner, *_ = make()
            runner.mcp = agent.ProgramMcp(script(folder, "mcp", "exec sleep 30\n"), lambda: dict(os.environ), 0.2)
            with self.assertRaisesRegex(agent.StepFailed, r"the MCP client for `server_status` took more than 0.2 s"):
                agent.run_page(runner)

    def test_a_hook_that_is_not_utf_8_or_cannot_start_fails_the_step(self) -> None:
        # Opus review of f9bd04717, nit: a `failed` line, not a traceback.
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            runner, *_ = make()
            runner.mcp = agent.ProgramMcp(script(folder, "mcp", "printf '\\377'\n"), lambda: dict(os.environ), 30)
            with self.assertRaisesRegex(agent.StepFailed, "the MCP client for `server_status` exited 0"):
                agent.run_page(runner)
            missing = str(folder / "no-such-hook")
            runner, *_ = make()
            runner.person = agent.ProgramPerson(missing, lambda: dict(os.environ), 30)
            with self.assertRaisesRegex(agent.StepFailed, "the person's part `setup` could not be started"):
                agent.run_page(runner)
            runner, *_ = make()
            runner.mcp = agent.ProgramMcp(missing, lambda: dict(os.environ), 30)
            with self.assertRaisesRegex(agent.StepFailed, "the MCP client for `server_status` could not be started"):
                agent.run_page(runner)

    def test_usage_errors_exit_2(self) -> None:
        for argv in (
            ["--version", "one"],
            ["--version", VERSION, "--sha-install", "xyz"],
            ["--version", VERSION, "--os", "windows"],
        ):
            with self.subTest(argv=argv), self.assertRaises(SystemExit) as stop:
                self.run_main("run", "new.md", "--person", "true", "--mcp", "true", *argv)
            self.assertEqual(stop.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
