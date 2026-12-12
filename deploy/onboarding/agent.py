# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""The scripted agent of the onboarding e2e test: no model, the page's steps run
in order the way an agent would run them.

- The page comes from a file (the repository's `new.md` on a PR) or an `http(s)` address (the site's preview
  build). It must pass the allowed-list check of `check_page.py` (E3) first; a page with findings runs nothing.
- Each step's `Run:` spans run in page order, the `Run (Linux):` or `Run (macOS):` variant of this machine only.
  Every command runs in a fresh `sh` started in a new empty folder (an agent may not keep the working directory,
  finding 12), with `DISPLAY` set to a dummy value and `SSH_CONNECTION`, `SSH_TTY` and `WAYLAND_DISPLAY` unset, so
  step 4's opener runs (E2's baseline).
- The runs before a `Check:` form one segment; the check is a fixed rule per step and segment (`RULES`), read on the
  segment's last run: a regex on its output or a field of its JSON line. A run before the last that exits non-zero
  fails the step. A segment the agent has no rule for, or a rule the page has no segment for, fails: the agent and
  the page change together.
- The person's part (E2: the setup page, the sample button) and the MCP calls (E7: `server_status`, `run_query`)
  are hooks. On the command line each is a program called as `PROGRAM ACTION [ARGUMENT]`, with the step 2 addresses
  in `KRISHIV_CONSOLE` and `KRISHIV_MCP` (empty when step 2 said `"mcp":null`, an install that serves no MCP: the
  first MCP call then stops the run); the person's program exits 0 when the person has done the action, and the
  MCP program prints one JSON object, `{"result": {...}}` or `{"error": {"code": ..., "retry_after_seconds": N}}`.
  The agent plays the person's answers: keep an existing install (step 2, exit 3), the sample dataset (step 6).
- The transcript (E4 searches it for secrets) is one JSON object per line: every command with its folder, exit
  code, stdout and stderr, every hook call and its answer, and the page's SHA-256 (E9).

Standard library only, like `check_page.py`.

Usage:
  agent.py run PAGE --version V [--sha-install HEX] --person PROGRAM --mcp PROGRAM [--transcript FILE]
               [--work DIR] [--os linux|macos] [--timeout SECONDS]

`--sha-install` fills a page that still holds `<sha-install>` (the repository's file); a page the site serves has the
hash on it already. Exit 0 when every step passed, 1 at the first failed step (one line on stderr naming it),
2 on a usage error.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Protocol

import check_page

DUMMY_DISPLAY = ":99"
UNSET_ENV = ("SSH_CONNECTION", "SSH_TTY", "WAYLAND_DISPLAY")
SHA_ON_PAGE = re.compile(r'echo "([0-9a-f]{64})  install\.sh"')
SAMPLE_QUERY = re.compile(r"^SELECT l_returnflag\b")
SAMPLE_ROWS = 4
MIN_DOCKER = 24
SETUP_WAITS = 3  # step 4: how often the agent asks the person to finish before the step fails
MAX_RETRY_WAIT = 120.0  # step 7: the longest `retry_after_seconds` the agent waits
COMPUTE_STARTING = "KRISHIV_MCP_COMPUTE_STARTING"


class StepFailed(Exception):
    """A step's check did not hold; the message names the step and what was seen."""


@dataclass
class Result:
    """One command's run."""

    command: str
    cwd: str
    exit: int
    stdout: str
    stderr: str


class Shell(Protocol):
    """Runs one page command in a fresh shell."""

    def run(self, command: str) -> Result: ...


class Person(Protocol):
    """The person's part (E2): returns when the person has done the action."""

    def act(self, action: str) -> None: ...


class Mcp(Protocol):
    """The agent's MCP client (E7): one tool call, its JSON answer (`result` or `error`)."""

    def call(self, tool: str, arguments: dict[str, Any]) -> dict[str, Any]: ...


class LocalShell:
    """`sh -c COMMAND` in a new empty folder under `work`, with E2's baseline display variables."""

    def __init__(self, work: Path, timeout: float, env: dict[str, str] | None = None) -> None:
        self.work = work
        self.timeout = timeout
        base = dict(os.environ if env is None else env)
        for name in UNSET_ENV:
            base.pop(name, None)
        base["DISPLAY"] = DUMMY_DISPLAY
        self.env = base

    def run(self, command: str) -> Result:
        cwd = tempfile.mkdtemp(prefix="step-", dir=self.work)
        try:
            done = _run(["sh", "-c", command], self.env, self.timeout, cwd=cwd)
        except OSError as error:
            raise StepFailed(f"`sh` could not be started: {error}") from error
        if done.timed_out:
            return Result(command, cwd, 124, done.stdout, done.stderr + "\n(timed out)")
        return Result(command, cwd, done.exit, done.stdout, done.stderr)


@dataclass
class Finished:
    """A program's exit code and output, decoded as UTF-8 with undecodable bytes replaced."""

    exit: int
    stdout: str
    stderr: str
    timed_out: bool


def _run(
    argv: list[str], env: dict[str, str], timeout: float, *, cwd: str | None = None, capture: bool = True
) -> Finished:
    """Run `argv` in a process group of its own; past `timeout` seconds the whole group is killed, so a command's
    children stop with it, and so is it when anything else ends the wait (a Ctrl-C, which no longer reaches the
    group from the terminal). The program reads `/dev/null` as stdin and has no controlling terminal: commands and
    hooks must not prompt. Raises OSError when the program cannot be started."""
    out = subprocess.PIPE if capture else None
    process = subprocess.Popen(
        argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True
    )
    timed_out = False
    try:
        stdout, stderr = process.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        stdout, stderr = process.communicate()
    except BaseException:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        raise
    return Finished(process.returncode, _text(stdout), _text(stderr), timed_out)


def _text(data: bytes | None) -> str:
    return "" if data is None else data.decode("utf-8", "replace")


@dataclass
class Segment:
    """The runs of one step up to its `Check:` line (`check` is None when no check follows)."""

    step: int
    index: int
    runs: list[str]
    check: int | None


@dataclass
class Plan:
    """The page as the agent runs it: segments in order, and the step-2 and step-7 text spans it needs."""

    segments: list[Segment]
    spans: dict[int, list[str]]


@dataclass
class Agent:
    """One run of the page."""

    shell: Shell
    person: Person
    mcp: Mcp
    version: str
    plan: Plan
    log: Callable[[dict[str, Any]], None]
    sha_install: str = ""
    sleep: Callable[[float], None] = time.sleep
    console: str = ""
    mcp_address: str | None = check_page.DEFAULT_MCP

    def run(self, command: str, step: int) -> Result:
        result = self.shell.run(command)
        self.log(
            {
                "kind": "command",
                "step": step,
                "command": command,
                "cwd": result.cwd,
                "exit": result.exit,
                "stdout": result.stdout,
                "stderr": result.stderr,
            }
        )
        return result

    def ask(self, action: str, step: int) -> None:
        self.log({"kind": "person", "step": step, "action": action})
        self.person.act(action)

    def tool(self, name: str, arguments: dict[str, Any], step: int) -> dict[str, Any]:
        if self.mcp_address is None:
            raise StepFailed(f"step {step}: the install serves no MCP (`\"mcp\":null` in step 2), so no `{name}`")
        answer = self.mcp.call(name, arguments)
        self.log({"kind": "mcp", "step": step, "tool": name, "arguments": arguments, "answer": answer})
        return answer


def page_os(name: str) -> str:
    """The `Run (<os>):` label this machine runs: `Linux` or `macOS`."""
    return {"linux": "Linux", "macos": "macOS", "darwin": "macOS"}[name.lower()]


def read_plan(text: str, os_label: str) -> Plan:
    """The page's segments: each step's runs for this machine, cut at each `Check:` line."""
    page = check_page.read_page(text)
    labels = {number: check_page.RUN_LABEL.match(line) for number, _, line in page.lines}
    segments: list[Segment] = []
    runs: list[str] = []
    current: int | None = None
    count: dict[int, int] = {}

    def close(step: int, check: int | None) -> None:
        nonlocal runs
        if runs or check is not None:
            segments.append(Segment(step, count.get(step, 0), runs, check))
            count[step] = count.get(step, 0) + 1
        runs = []

    for event in page.events:
        if event.step is None:
            continue
        if current is not None and event.step != current:
            close(current, None)
        current = event.step
        if event.run is None:
            close(event.step, event.line)
            continue
        label = labels.get(event.line)
        variant = label.group(1) if label else None
        if variant is None or variant == os_label:
            runs.append(event.run)
    if current is not None:
        close(current, None)
    spans: dict[int, list[str]] = {}
    for span in page.spans:
        if span.step is not None and not span.run:
            spans.setdefault(span.step, []).append(span.text)
    return Plan(segments, spans)


def last_json(result: Result, step: int) -> dict[str, Any]:
    """The JSON object on the run's last stdout line (the I5 status line)."""
    lines = result.stdout.strip().splitlines()
    try:
        value = json.loads(lines[-1]) if lines else None
    except json.JSONDecodeError:
        value = None
    if not isinstance(value, dict):
        raise StepFailed(f"step {step}: the last line is not one JSON object (exit {result.exit}): {result.stdout!r}")
    return value


def need_exit_zero(result: Result, step: int) -> None:
    if result.exit != 0:
        raise StepFailed(f"step {step}: `{result.command}` exited {result.exit}: {result.stderr.strip()!r}")


def check_docker(agent: Agent, result: Result) -> None:
    """Step 1: a Docker server version 24 or newer."""
    need_exit_zero(result, 1)
    match = re.match(r"\s*(\d+)\.", result.stdout)
    if not match or int(match.group(1)) < MIN_DOCKER:
        raise StepFailed(f"step 1: Docker server {result.stdout.strip()!r}, {MIN_DOCKER} or newer is needed")


def check_hash(agent: Agent, result: Result) -> None:
    """Step 2, first check: `install.sh: OK`; anything else stops before the installer runs."""
    need_exit_zero(result, 2)
    if not re.search(r"^install\.sh: OK$", result.stdout, re.MULTILINE):
        raise StepFailed(f"step 2: the hash check did not print `install.sh: OK`: {result.stdout!r}")


def check_install(agent: Agent, result: Result) -> None:
    """Step 2, second check: `"ready":true` on the last line; exit 3 means keep the install (`--reuse`)."""
    if result.exit == 3:
        reuse = check_page.fill(
            check_page.ALLOWED_RUN[2][4], agent.version, agent.sha_install, agent.mcp_address or check_page.DEFAULT_MCP
        )
        if reuse not in agent.plan.spans.get(2, []):
            raise StepFailed("step 2: exit 3, and the page does not name the `--reuse` command in step 2")
        agent.log({"kind": "answer", "step": 2, "answer": "keep the existing install"})
        result = agent.run(reuse, 2)
    need_exit_zero(result, 2)
    status = last_json(result, 2)
    if status.get("ready") is not True:
        raise StepFailed(f"step 2: the install is not ready: {status}")
    if not isinstance(status.get("console"), str) or not status["console"]:
        raise StepFailed(f"step 2: the last line names no `console` address: {status}")
    # `"mcp":null` is an install that serves no MCP (0.1: no MCP token issuer yet); the MCP steps then stop.
    mcp = status.get("mcp", "")
    if mcp is not None and (not isinstance(mcp, str) or not mcp):
        raise StepFailed(f"step 2: the last line names no `mcp` address: {status}")
    agent.console = status["console"]
    agent.mcp_address = mcp


def check_health(agent: Agent, result: Result) -> None:
    """Step 3: `"ready":true` and this release's version."""
    status = last_json(result, 3)
    if status.get("ready") is not True or status.get("version") != agent.version:
        raise StepFailed(f"step 3: expected ready and version {agent.version}: {status}")


def check_setup_open(agent: Agent, result: Result) -> None:
    """Step 4, first check: the opener's line; the person sets up in the browser after `opened setup page`."""
    line = result.stdout.strip().splitlines()[-1] if result.stdout.strip() else ""
    if result.exit == 0 and line == "opened setup page":
        agent.ask("setup", 4)
        return
    if result.exit == 0 and line == "setup already done":
        return
    raise StepFailed(f"step 4: `{result.command}` printed {line!r} (exit {result.exit}); stop")


def check_setup_done(agent: Agent, result: Result) -> None:
    """Step 4, second check: `"setup":"done"`; while pending, ask the person to finish and run the check again."""
    for attempt in range(SETUP_WAITS + 1):
        status = last_json(result, 4)
        if status.get("setup") == "done":
            return
        if status.get("setup") != "pending" or attempt == SETUP_WAITS:
            break
        agent.ask("finish setup", 4)
        result = agent.run(result.command, 4)
    raise StepFailed(f"step 4: setup is not done: {status}")


def check_server_status(agent: Agent, result: Result | None) -> None:
    """Step 5: the tool `server_status` answers with the server's version."""
    answer = agent.tool("server_status", {}, 5).get("result")
    if not isinstance(answer, dict) or not answer.get("version"):
        raise StepFailed(f"step 5: `server_status` gave no version: {answer}")


def check_first_query(agent: Agent, result: Result | None) -> None:
    """Step 7: `run_query` with the sample's query gives its 4 rows; one compute-starting answer is waited out."""
    queries = [span for span in agent.plan.spans.get(7, []) if SAMPLE_QUERY.match(span)]
    if len(queries) != 1:
        raise StepFailed(f"step 7: the page names {len(queries)} sample queries, not one")
    for attempt in range(2):
        answer = agent.tool("run_query", {"sql": queries[0]}, 7)
        error = answer.get("error")
        if isinstance(error, dict) and error.get("code") == COMPUTE_STARTING and attempt == 0:
            wait = error.get("retry_after_seconds")
            if not isinstance(wait, (int, float)) or not 0 <= wait <= MAX_RETRY_WAIT:
                raise StepFailed(f"step 7: compute starting without a usable wait: {error}")
            agent.sleep(float(wait))
            continue
        if error is not None:
            raise StepFailed(f"step 7: `run_query` failed: {error}")
        rows = (answer.get("result") or {}).get("rows")
        if not isinstance(rows, list) or len(rows) != SAMPLE_ROWS:
            raise StepFailed(f"step 7: the sample's answer has {SAMPLE_ROWS} rows, got {answer.get('result')}")
        return
    raise StepFailed("step 7: a second compute-starting answer")


# The rule per (step, segment): the segments of the approved page, in order. Step 6 has no check: the agent
# plays the person's answer (the sample) before step 7.
RULES: dict[tuple[int, int], Callable[[Agent, Any], None]] = {
    (1, 0): check_docker,
    (2, 0): check_hash,
    (2, 1): check_install,
    (3, 0): check_health,
    (4, 0): check_setup_open,
    (4, 1): check_setup_done,
    (5, 0): check_server_status,
    (7, 0): check_first_query,
}


def run_page(agent: Agent) -> None:
    """Every segment in page order; raises `StepFailed` at the first failure."""
    found = {(segment.step, segment.index) for segment in agent.plan.segments}
    unchecked = [s for s in agent.plan.segments if s.check is None]
    if unchecked:
        raise StepFailed(f"step {unchecked[0].step}: runs with no `Check:` after them")
    if found != set(RULES):
        extra = sorted(found - set(RULES))
        missing = sorted(set(RULES) - found)
        raise StepFailed(
            f"the page's checks and the agent's rules differ: no rule for {extra}, not on the page {missing}"
        )
    for segment in agent.plan.segments:
        if segment.step == 7:
            agent.ask("sample", 6)  # step 6: the person's answer is the sample dataset
        result: Result | None = None
        for position, command in enumerate(segment.runs):
            result = agent.run(command, segment.step)
            if position < len(segment.runs) - 1:
                need_exit_zero(result, segment.step)
        RULES[(segment.step, segment.index)](agent, result)


class ProgramPerson:
    """The person's part as a program: `PROGRAM ACTION`, exit 0 when done; stopped after `timeout` seconds."""

    def __init__(self, program: str, env: Callable[[], dict[str, str]], timeout: float) -> None:
        self.program = program
        self.env = env
        self.timeout = timeout

    def act(self, action: str) -> None:
        try:
            done = _run([self.program, action], self.env(), self.timeout, capture=False)
        except OSError as error:
            raise StepFailed(f"the person's part `{action}` could not be started: {error}") from error
        if done.timed_out:
            raise StepFailed(f"the person's part `{action}` took more than {self.timeout:g} s")
        if done.exit != 0:
            raise StepFailed(f"the person's part `{action}` exited {done.exit}")


class ProgramMcp:
    """The MCP client as a program: `PROGRAM TOOL JSON-ARGUMENTS`, one JSON object on stdout; stopped after `timeout`
    seconds."""

    def __init__(self, program: str, env: Callable[[], dict[str, str]], timeout: float) -> None:
        self.program = program
        self.env = env
        self.timeout = timeout

    def call(self, tool: str, arguments: dict[str, Any]) -> dict[str, Any]:
        try:
            done = _run([self.program, tool, json.dumps(arguments)], self.env(), self.timeout)
        except OSError as error:
            raise StepFailed(f"the MCP client for `{tool}` could not be started: {error}") from error
        if done.timed_out:
            raise StepFailed(f"the MCP client for `{tool}` took more than {self.timeout:g} s")
        try:
            answer = json.loads(done.stdout)
        except json.JSONDecodeError:
            answer = None
        if done.exit != 0 or not isinstance(answer, dict):
            raise StepFailed(f"the MCP client for `{tool}` exited {done.exit}: {done.stderr.strip()!r}")
        return answer


def fetch(page: str) -> bytes:
    """The page's bytes from a file or an `http(s)` address."""
    if page.startswith(("https://", "http://")):
        with urllib.request.urlopen(page, timeout=30) as answer:  # the scheme is checked above
            return answer.read()
    return Path(page).read_bytes()


def prepare(data: bytes, version: str, sha_install: str | None, os_label: str) -> tuple[str, str, Plan]:
    """The page filled, checked (E3) and planned; raises `StepFailed` when it may not run."""
    text = data.decode("utf-8")
    if "<sha-install>" in text:
        if sha_install is None:
            raise StepFailed("the page holds `<sha-install>`: give --sha-install")
        text = text.replace("<sha-install>", sha_install)
    text = text.replace("<v>", version)
    shas = set(SHA_ON_PAGE.findall(text))
    if len(shas) != 1 or (sha_install is not None and shas != {sha_install}):
        raise StepFailed(f"the page's hash checks name {sorted(shas)}, not one install.sh hash")
    sha = shas.pop()
    findings = check_page.check(text, version=version, sha_install=sha)
    if findings:
        raise StepFailed("the page fails the allowed-list check, nothing ran: " + "; ".join(findings))
    return text, sha, read_plan(text, os_label)


def main(argv: list[str] | None = None) -> int:
    """The command line (see the module text)."""
    parser = argparse.ArgumentParser(description="The onboarding e2e test's scripted agent (no model).")
    commands = parser.add_subparsers(dest="command", required=True)
    run_cmd = commands.add_parser("run", help="run the page's steps")
    run_cmd.add_argument("page", help="a file or an http(s) address")
    run_cmd.add_argument("--version", required=True, help="the release version the page installs")
    run_cmd.add_argument("--sha-install", help="fills `<sha-install>` on the repository's page")
    run_cmd.add_argument("--person", required=True, help="the person's program (E2)")
    run_cmd.add_argument("--mcp", required=True, help="the MCP client program (E7)")
    run_cmd.add_argument("--transcript", type=Path, help="write the transcript here (JSON lines)")
    run_cmd.add_argument("--work", type=Path, help="the folder the per-command folders are made in")
    run_cmd.add_argument("--os", default=sys.platform, help="linux or macos (default: this machine)")
    run_cmd.add_argument("--timeout", type=float, default=900.0, help="seconds one command or hook call may take")
    args = parser.parse_args(argv)
    if not check_page.RELEASE_VERSION.fullmatch(args.version):
        parser.error("--version is a release version, such as 0.1.0")
    if args.sha_install is not None and not re.fullmatch(r"[0-9a-f]{64}", args.sha_install):
        parser.error("--sha-install is 64 lower-case hex digits")
    try:
        os_label = page_os(args.os)
    except KeyError:
        parser.error("--os is linux or macos")

    entries: list[dict[str, Any]] = []
    sink = args.transcript.open("w", encoding="utf-8") if args.transcript else None

    def log(entry: dict[str, Any]) -> None:
        entries.append(entry)
        if sink is not None:
            sink.write(json.dumps(entry) + "\n")
            sink.flush()

    work = args.work or Path(tempfile.mkdtemp(prefix="krishiv-agent-"))
    work.mkdir(parents=True, exist_ok=True)
    try:
        data = fetch(args.page)
        log({"kind": "page", "source": args.page, "sha256": check_page.page_hash(data)})
        _, sha, plan = prepare(data, args.version, args.sha_install, os_label)
        agent: Agent | None = None

        def env() -> dict[str, str]:
            # The hooks read the step 2 addresses as the run sets them.
            console = agent.console if agent else ""
            mcp = agent.mcp_address if agent else check_page.DEFAULT_MCP
            return {**os.environ, "KRISHIV_CONSOLE": console, "KRISHIV_MCP": mcp or ""}

        agent = Agent(
            LocalShell(work, args.timeout),
            ProgramPerson(args.person, env, args.timeout),
            ProgramMcp(args.mcp, env, args.timeout),
            args.version,
            plan,
            log,
            sha_install=sha,
        )
        run_page(agent)
        log({"kind": "passed"})
    except StepFailed as failed:
        log({"kind": "failed", "message": str(failed)})
        print(f"agent: {failed}", file=sys.stderr)
        return 1
    finally:
        if sink is not None:
            sink.close()
    print("agent: every step passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
