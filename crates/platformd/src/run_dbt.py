# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Runs dbt once in a job task's sandbox (`job_dbt.rs` puts this file, `run.json` and `project.pack` into its home).

It unpacks the project, writes a profile outside it, installs the project's packages when it names some, runs dbt and
leaves dbt's `run_results.json` where the sandbox keeps files. The token of the identity the job runs as is only in the
environment of the dbt process that needs it: not in an argument, not in the profile and not in a file that is kept.

It exits with what dbt exits with, except for the codes below; `krishiv-platform-jobs/src/dbt.rs` knows them too.
"""

import contextlib
import importlib.util
import json
import os
import shutil
import signal
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlsplit

EXIT_PROJECT = 65
EXIT_PACKAGES = 66
EXIT_NO_DBT = 67

# dbt hides the values of variables with this prefix in what it prints.
TOKEN = "DBT_ENV_SECRET_KRISHIV_TOKEN"
RESULTS = "run_results.json"
# The most bytes of it that are kept, and how many are read at a time.
MAX_RESULTS = 10 << 20
BLOCK = 1 << 20


def say(text):
    print(f"krishiv: {text}", file=sys.stderr, flush=True)


def profile(run):
    """One target of the adapter's type. The endpoint is the compute's router, which speaks TLS only."""
    at = urlsplit(os.environ["KRISHIV_FLIGHT_SQL_URI"])
    target = {
        "type": "krishiv",
        "host": at.hostname,
        "port": at.port,
        "tls": True,
        "token": "{{ env_var('" + TOKEN + "') }}",
        "schema": run["schema"],
        "threads": run["threads"],
        "task": "{{ env_var('KRISHIV_DBT_TASK') }}",
    }
    if run.get("catalog"):
        target["catalog"] = run["catalog"]
    return {"krishiv": {"target": "krishiv", "outputs": {"krishiv": target}}}


def unpack(packed, project):
    """A line of JSON with each path and size, then the contents in that order. No path leads out of `project`."""
    with packed.open("rb") as file:
        for path, size in json.loads(file.readline()):
            place = Path(os.path.normpath(project / path))
            if not place.is_relative_to(project) or place == project:
                raise ValueError(f"{path!r} is not in the project")
            place.parent.mkdir(parents=True, exist_ok=True)
            place.write_bytes(file.read(size))


def has_adapter():
    try:
        return importlib.util.find_spec("dbt.adapters.krishiv") is not None
    except ModuleNotFoundError:
        return False


def start(command, project, env):
    """The exit code of `command`. A stop of the sandbox reaches it as an interrupt, on which dbt cancels its queries."""
    child = subprocess.Popen(command, cwd=project, env=env)
    signal.signal(signal.SIGTERM, lambda *_: child.send_signal(signal.SIGINT))
    code = child.wait()
    return code if code >= 0 else 128 - code


def holds(path, text):
    """Whether the file has `text` in it, also where two blocks meet."""
    with path.open("rb") as file:
        end = b""
        while block := file.read(BLOCK):
            if text in end + block:
                return True
            end = (end + block)[-len(text) :]
    return False


def keep(results, kept, token):
    """Copies dbt's results to where the sandbox keeps files. dbt is over: nothing here changes how it ended."""
    part = results.with_suffix(".part")
    try:
        if results.stat().st_size > MAX_RESULTS:
            say(f"dbt's results have more than {MAX_RESULTS >> 20} MiB and are not kept")
        elif holds(results, token.encode()):
            say("dbt's results hold the token of this run and are not kept")
        else:
            # Under its own name only when it is whole.
            shutil.copyfile(results, part)
            part.replace(kept)
    except OSError as error:
        say(f"dbt's results cannot be kept: {error}")
        with contextlib.suppress(OSError):
            part.unlink(missing_ok=True)


def main():
    home = Path.cwd()
    run = json.loads((home / "run.json").read_text("utf-8"))
    dbt = shutil.which("dbt")
    if dbt is None:
        say("this sandbox's image has no `dbt`")
        return EXIT_NO_DBT

    # Not `dbt`: Python looks for modules beside this file.
    work = home / "work"
    project, profiles, target = work / "project", work / "profiles", work / "target"
    for folder in (project, profiles, target):
        folder.mkdir(parents=True)
    unpack(home / "project.pack", project)
    # JSON is YAML, and needs no quoting of its own.
    (profiles / "profiles.yml").write_text(json.dumps(profile(run)), "utf-8")

    env = dict(os.environ)
    env.update(
        DBT_SEND_ANONYMOUS_USAGE_STATS="false",
        DBT_USE_COLORS="false",
        # Not arguments: `dbt deps` takes no `--target-path`.
        DBT_TARGET_PATH=str(target),
        DBT_LOG_PATH=str(work / "logs"),
    )
    places = [
        f"--project-dir={project}",
        f"--profiles-dir={profiles}",
        "--profile=krishiv",
        "--target=krishiv",
    ]

    named = any((project / name).is_file() for name in ("packages.yml", "dependencies.yml"))
    if named and not (project / "dbt_packages").is_dir():
        # A package's address may name a variable.
        variables = [a for a in run["arguments"] if a.startswith("--vars=")]
        code = start([dbt, "deps", *variables, *places], project, env)
        if code != 0:
            say(f"`dbt deps` exited with {code}")
            return EXIT_PACKAGES

    # Read as late as it can be: dbt keeps this one until its end.
    token = Path(os.environ["SSL_CERT_FILE"]).with_name("token").read_text("utf-8").strip()
    # `deps` writes into the target folder too; what is read below is this run's.
    for name in (RESULTS, "manifest.json"):
        (target / name).unlink(missing_ok=True)
    code = start([dbt, *run["arguments"], *places], project, {**env, TOKEN: token})

    results = target / RESULTS
    if os.path.isfile(results):
        keep(results, home / RESULTS, token)
    elif code == 2 and not (target / "manifest.json").is_file():
        if not has_adapter():
            say("this sandbox's image has no dbt adapter for krishiv")
            return EXIT_NO_DBT
        return EXIT_PROJECT
    return code


if __name__ == "__main__":
    sys.exit(main())
