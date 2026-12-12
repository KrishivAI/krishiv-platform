# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""The onboarding e2e test's egress check: the test container reaches
only `krishiv.ai` and the hosts of the release's manifest, and the install's telemetry is `off`.

- The allowed destinations, each a host and a port (R3 names the downloads, not any service on an allowed host;
  Opus review of 0a5999d4a, F5): `krishiv.ai` on 443, the host of each of the manifest's file addresses
  (`COMPOSE_URL`, `BINARY_URL_*`) on that address's port (its scheme's when it names none), and the registries of
  its images (`IMAGE_*`, a Docker reference: a first part with a `.` or a `:`, or `localhost`, names the registry,
  otherwise Docker Hub) on 443: a registry is allowed on 443 only, so an image on a registry with its own port
  (`registry.example:5000/...`) fails E5 (fails closed; the release's images are on GHCR and Docker Hub). A
  registry pulls through a fixed set of hosts of its own (`REGISTRY_HOSTS`: Docker Hub's auth and blob hosts,
  GitHub's package blob host); those are the image's hosts. That set and the redirect
  host of a release file are not yet taken from a real pull through the proxy (F6): a host missing from it fails
  the run (fails closed), and the first real E5 run names it.
  The manifest is the rendered `install.sh` the run used; a placeholder left in it (`@@...@@`) is refused.
- The egress is the logging proxy's access log, Squid's native format (`time elapsed client code/status bytes
  method URL ...`; a `CONNECT` names `host:port`). Every request counts, a refused one too. A line with method `-`
  and an `error:` URL is a connection closed before its request (`error:transaction-end-before-headers`,
  `error:invalid-request`: a health probe, an aborted TLS handshake): it carries no egress and is counted apart
  (F4). A log with no request fails: the proxy was not in the path.
- Telemetry: every `krishiv status --json` line in the agent's transcript (a stdout line that is a JSON object
  with a `setup` field) must carry `"telemetry": "off"`, and there must be one.

Standard library only, like `check_page.py`.

Usage:
  egress_check.py MANIFEST PROXY_LOG --transcript FILE

Exit 0 when every host is allowed and the telemetry check passed, 1 otherwise (one line per finding on stderr),
2 on a usage error (a missing file, an unrendered manifest).
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import urllib.parse
from dataclasses import dataclass
from pathlib import Path
from typing import Any

HTTPS = 443
ALWAYS = frozenset({("krishiv.ai", HTTPS)})
SCHEME_PORTS = {"http": 80, "https": 443}
DOCKER_HUB = "docker.io"
# The hosts a registry's pull goes through besides its own name.
REGISTRY_HOSTS: dict[str, frozenset[str]] = {
    DOCKER_HUB: frozenset({"registry-1.docker.io", "auth.docker.io", "production.cloudflare.docker.com"}),
    "ghcr.io": frozenset({"ghcr.io", "pkg-containers.githubusercontent.com"}),
}
PLACEHOLDER = re.compile(r"@@([A-Z0-9_]+)@@")
ASSIGNMENT = re.compile(r"^\s*([A-Z][A-Z0-9_]*)='([^']*)'\s*$")
FILE_KEYS = re.compile(r"^(COMPOSE_URL|BINARY_URL_[A-Z0-9_]+)$")
IMAGE_KEYS = re.compile(r"^IMAGE_[A-Z0-9_]+$")


class ManifestError(ValueError):
    """The manifest cannot be used."""


def normal_host(host: str) -> str:
    """A host name compared: lower case, no trailing dot, no IPv6 brackets."""
    return host.strip().strip("[]").rstrip(".").lower()


def image_registry(reference: str) -> str:
    """The registry a Docker image reference pulls from."""
    first, slash, _ = reference.partition("/")
    if slash and ("." in first or ":" in first or first == "localhost"):
        return normal_host(first.split(":")[0] if first.count(":") == 1 else first)
    return DOCKER_HUB


def manifest_hosts(text: str) -> frozenset[tuple[str, int]]:
    """The allowed (host, port) pairs of a rendered `install.sh`: `krishiv.ai`, its file hosts and its image hosts."""
    left = sorted(set(PLACEHOLDER.findall(text)))
    if left:
        raise ManifestError(f"the manifest is not rendered: {', '.join(left)}")
    values = {m.group(1): m.group(2) for line in text.splitlines() if (m := ASSIGNMENT.match(line))}
    hosts = set(ALWAYS)
    files = [value for key, value in values.items() if FILE_KEYS.match(key)]
    images = [value for key, value in values.items() if IMAGE_KEYS.match(key)]
    if not files or not images:
        raise ManifestError("the manifest names no file address or no image")
    for url in files:
        parts = urllib.parse.urlsplit(url)
        try:
            port = parts.port or SCHEME_PORTS.get(parts.scheme)
        except ValueError:
            port = None
        if not parts.hostname or port is None:
            raise ManifestError(f"not an address: {url}")
        hosts.add((normal_host(parts.hostname), port))
    for image in images:
        registry = image_registry(image)
        hosts |= {(host, HTTPS) for host in REGISTRY_HOSTS.get(registry, frozenset({registry}))}
    return frozenset(hosts)


def request_destination(method: str, target: str) -> tuple[str, int] | None:
    """The (host, port) of one logged request: `host:port` for a `CONNECT` (a port is required), an absolute address
    otherwise (its port, else its scheme's); None when there is none."""
    connect = method.upper() == "CONNECT"
    parts = urllib.parse.urlsplit(f"//{target}" if connect else target)
    try:
        port = parts.port if connect else parts.port or SCHEME_PORTS.get(parts.scheme)
    except ValueError:
        return None
    if not parts.hostname or port is None:
        return None
    return normal_host(parts.hostname), port


def no_request(fields: list[str]) -> bool:
    """A Squid line for a connection closed before its request: method `-`, an `error:` URL."""
    return fields[5] == "-" and fields[6].startswith("error:")


@dataclass(frozen=True)
class Egress:
    """The proxy log read: the findings, and the counts of requests and of connections with no request."""

    findings: list[str]
    requests: int
    no_requests: int


def read_egress(allowed: frozenset[tuple[str, int]], log: str) -> Egress:
    """The proxy log against the allowed destinations."""
    findings: list[str] = []
    seen: set[tuple[str, int]] = set()
    requests = no_requests = 0
    for number, line in enumerate(log.splitlines(), start=1):
        fields = line.split()
        if not fields:
            continue
        if len(fields) < 7:
            findings.append(f"proxy log line {number}: not Squid's native format")
            continue
        if no_request(fields):
            no_requests += 1
            continue
        requests += 1
        destination = request_destination(fields[5], fields[6])
        if destination is None:
            findings.append(f"proxy log line {number}: no host and port in {fields[5]} {fields[6]}")
        elif destination not in allowed and destination not in seen:
            seen.add(destination)
            host, port = destination
            shown = f"[{host}]" if ":" in host else host
            findings.append(f"egress to {shown}:{port} (proxy log line {number}, {fields[5]})")
    if requests == 0:
        findings.append("the proxy logged no request: it was not in the path")
    return Egress(findings, requests, no_requests)


def egress_findings(allowed: frozenset[tuple[str, int]], log: str) -> list[str]:
    """One finding per destination outside the allowed set (with its first log line), or one for an empty log."""
    return read_egress(allowed, log).findings


def status_lines(transcript: str) -> list[dict[str, Any]]:
    """The `krishiv status --json` objects printed by the agent's commands."""
    found: list[dict[str, Any]] = []
    for line in transcript.splitlines():
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        if not isinstance(entry, dict) or entry.get("kind") != "command":
            continue
        for out in str(entry.get("stdout", "")).splitlines():
            try:
                value = json.loads(out)
            except ValueError:
                continue
            if isinstance(value, dict) and "setup" in value:
                found.append(value)
    return found


def telemetry_findings(transcript: str) -> list[str]:
    """A finding when no status line was printed or one does not say `"telemetry": "off"`."""
    lines = status_lines(transcript)
    if not lines:
        return ["no `krishiv status --json` line in the transcript"]
    return [
        f'status line {index}: telemetry is {json.dumps(line.get("telemetry"))}, not "off"'
        for index, line in enumerate(lines, start=1)
        if line.get("telemetry") != "off"
    ]


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="egress_check.py")
    parser.add_argument("manifest", type=Path)
    parser.add_argument("proxy_log", type=Path)
    parser.add_argument("--transcript", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        allowed = manifest_hosts(args.manifest.read_text(encoding="utf-8"))
        log = args.proxy_log.read_text(encoding="utf-8", errors="replace")
        transcript = args.transcript.read_text(encoding="utf-8")
    except (OSError, ValueError) as error:
        print(f"egress_check: {error}", file=sys.stderr)
        return 2
    egress = read_egress(allowed, log)
    findings = egress.findings + telemetry_findings(transcript)
    for finding in findings:
        print(finding, file=sys.stderr)
    if findings:
        return 1
    print(
        f"egress ok: {egress.requests} requests to {len(allowed)} allowed destinations, "
        f"{egress.no_requests} connections with no request"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
