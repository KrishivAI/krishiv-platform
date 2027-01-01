# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Tests of `egress_check.py`, the e2e test's egress and telemetry check (E5).

Run: `python3 -m unittest discover -s deploy/onboarding` (standard library only).
"""

from __future__ import annotations

import contextlib
import io
import json
import re
import tempfile
import unittest
from pathlib import Path

import egress_check

TEMPLATE = (Path(__file__).parent.parent / "install" / "install.sh").read_text(encoding="utf-8")
DIGEST = "@sha256:" + "0" * 64
FILLED = {
    "VERSION": "0.1.0",
    "COMPOSE_URL": "https://krishiv.ai/install/0.1.0/compose.yml",
    "COMPOSE_SHA256": "ab" * 32,
    "BINARY_URL_X86_64": "https://github.com/KrishivAI/krishiv-platform/releases/download/v0.1.0/x86_64.tar.gz",
    "BINARY_SHA256_X86_64": "cd" * 32,
    "BINARY_URL_AARCH64": "https://github.com/KrishivAI/krishiv-platform/releases/download/v0.1.0/aarch64.tar.gz",
    "BINARY_SHA256_AARCH64": "ef" * 32,
    "IMAGE_PLATFORMD": "ghcr.io/krishivai/platformd" + DIGEST,
    "IMAGE_POSTGRES": "postgres:16" + DIGEST,
    "IMAGE_MINIO": "minio/minio" + DIGEST,
    "IMAGE_DATAPLANE": "ghcr.io/krishivai/dataplane" + DIGEST,
    "HOST_CLI": "cat >\"$dir/krishiv\" <<'CLI'\n#!/bin/sh\nCLI",
    "SIGNER_IDENTITY": "https://github.com/KrishivAI/krishiv-platform/.github/workflows/release.yml@refs/tags/v0.1.0",
    # The store's role bootstrap (bootstrap_roles.sql), filled into install.sh's here-document; no host in it.
    "ROLES_SQL": "CREATE ROLE krishiv_platform_owner NOLOGIN;",
}
MANIFEST = re.sub(r"@@([A-Z0-9_]+)@@", lambda m: FILLED[m.group(1)], TEMPLATE)
ALLOWED = egress_check.manifest_hosts(MANIFEST)


def squid(method: str, url: str, code: str = "TCP_TUNNEL/200") -> str:
    return f"1733360000.123    245 172.18.0.2 {code} 5123 {method} {url} - HIER_DIRECT/1.2.3.4 -"


def status(**fields: object) -> str:
    stdout = "install: done\n" + json.dumps({"setup": "pending", **fields})
    return json.dumps({"kind": "command", "step": 2, "command": "sh install.sh", "stdout": stdout})


class Manifest(unittest.TestCase):
    def test_hosts_of_the_rendered_template(self) -> None:
        self.assertEqual(
            ALLOWED,
            {
                ("krishiv.ai", 443),
                ("github.com", 443),
                ("ghcr.io", 443),
                ("pkg-containers.githubusercontent.com", 443),
                ("registry-1.docker.io", 443),
                ("auth.docker.io", 443),
                ("production.cloudflare.docker.com", 443),
            },
        )

    def test_unrendered_template_is_refused(self) -> None:
        with self.assertRaisesRegex(egress_check.ManifestError, "not rendered: BINARY_SHA256_AARCH64"):
            egress_check.manifest_hosts(TEMPLATE)

    def test_placeholder_outside_an_assignment_is_refused(self) -> None:
        with self.assertRaisesRegex(egress_check.ManifestError, "not rendered: HOST_CLI$"):
            egress_check.manifest_hosts(MANIFEST + "@@HOST_CLI@@\n")

    def test_manifest_without_files_or_images_is_refused(self) -> None:
        for text in ("COMPOSE_URL='https://krishiv.ai/c.yml'\n", "IMAGE_X='postgres:16'\n", ""):
            with self.subTest(text=text), self.assertRaisesRegex(egress_check.ManifestError, "names no"):
                egress_check.manifest_hosts(text)

    def test_file_address_without_host_or_port_is_refused(self) -> None:
        for url in ("compose.yml", "ftp://files.example/c.yml", "https://files.example:99999/c.yml"):
            with self.subTest(url=url), self.assertRaisesRegex(egress_check.ManifestError, "not an address"):
                egress_check.manifest_hosts(f"COMPOSE_URL='{url}'\nIMAGE_A='postgres:16'\n")

    def test_file_address_port(self) -> None:
        text = (
            "COMPOSE_URL='http://files.example/c.yml'\nBINARY_URL_A='https://bin.example:8443/b'\nIMAGE_A='quay.io/x'\n"
        )
        self.assertEqual(
            egress_check.manifest_hosts(text),
            {("krishiv.ai", 443), ("files.example", 80), ("bin.example", 8443), ("quay.io", 443)},
        )

    def test_image_registries(self) -> None:
        cases = {
            "postgres:16": "docker.io",
            "minio/minio:latest": "docker.io",
            "ghcr.io/krishivai/platformd@sha256:00": "ghcr.io",
            "Registry.Example.com:5000/a/b": "registry.example.com",
            "localhost/x": "localhost",
            "localhost:5000/x": "localhost",
        }
        for reference, registry in cases.items():
            with self.subTest(reference=reference):
                self.assertEqual(egress_check.image_registry(reference), registry)

    def test_unknown_registry_allows_only_itself(self) -> None:
        text = "COMPOSE_URL='https://files.example/c.yml'\nIMAGE_A='quay.io/x/y'\n"
        self.assertEqual(
            egress_check.manifest_hosts(text), {("krishiv.ai", 443), ("files.example", 443), ("quay.io", 443)}
        )


class Egress(unittest.TestCase):
    def test_allowed_requests(self) -> None:
        log = "\n".join(
            [
                squid("CONNECT", "krishiv.ai:443"),
                squid("CONNECT", "KRISHIV.AI.:443"),
                squid("CONNECT", "ghcr.io:443"),
                squid("GET", "https://registry-1.docker.io/v2/"),
                squid("GET", "http://registry-1.docker.io:443/v2/"),
                "",
            ]
        )
        self.assertEqual(egress_check.egress_findings(ALLOWED, log), [])

    def test_other_hosts_fail_once_each_refused_too(self) -> None:
        log = "\n".join(
            [
                squid("CONNECT", "krishiv.ai:443"),
                squid("CONNECT", "telemetry.example:443"),
                squid("GET", "http://telemetry.example/x", "TCP_DENIED/403"),
                squid("CONNECT", "[2001:db8::1]:443", "TCP_DENIED/403"),
            ]
        )
        self.assertEqual(
            egress_check.egress_findings(ALLOWED, log),
            [
                "egress to telemetry.example:443 (proxy log line 2, CONNECT)",
                "egress to telemetry.example:80 (proxy log line 3, GET)",
                "egress to [2001:db8::1]:443 (proxy log line 4, CONNECT)",
            ],
        )

    def test_other_ports_of_an_allowed_host_fail(self) -> None:
        # F5: R3 names the downloads, not any service on an allowed host.
        log = "\n".join(
            [
                squid("CONNECT", "krishiv.ai:22"),
                squid("CONNECT", "krishiv.ai:22"),
                squid("GET", "http://krishiv.ai/install.sh", "TCP_MISS/301"),
                squid("CONNECT", "ghcr.io:8443"),
            ]
        )
        self.assertEqual(
            egress_check.egress_findings(ALLOWED, log),
            [
                "egress to krishiv.ai:22 (proxy log line 1, CONNECT)",
                "egress to krishiv.ai:80 (proxy log line 3, GET)",
                "egress to ghcr.io:8443 (proxy log line 4, CONNECT)",
            ],
        )

    def test_bad_lines(self) -> None:
        log = "\n".join(
            [
                "short line",
                squid("GET", "/relative"),
                squid("CONNECT", "krishiv.ai"),
                squid("GET", "ftp://krishiv.ai/x"),
            ]
        )
        self.assertEqual(
            egress_check.egress_findings(ALLOWED, log),
            [
                "proxy log line 1: not Squid's native format",
                "proxy log line 2: no host and port in GET /relative",
                "proxy log line 3: no host and port in CONNECT krishiv.ai",
                "proxy log line 4: no host and port in GET ftp://krishiv.ai/x",
            ],
        )

    def test_connections_with_no_request_are_counted_apart(self) -> None:
        # F4: Squid's lines for a connection closed before its request carry no egress.
        log = "\n".join(
            [
                squid("-", "error:transaction-end-before-headers", "NONE_NONE/000"),
                squid("CONNECT", "krishiv.ai:443"),
                squid("-", "error:invalid-request", "NONE_NONE/400"),
            ]
        )
        egress = egress_check.read_egress(ALLOWED, log)
        self.assertEqual((egress.findings, egress.requests, egress.no_requests), ([], 1, 2))

    def test_only_no_request_lines_is_no_request(self) -> None:
        log = squid("-", "error:transaction-end-before-headers", "NONE_NONE/000")
        self.assertEqual(
            egress_check.egress_findings(ALLOWED, log), ["the proxy logged no request: it was not in the path"]
        )

    def test_a_dash_method_with_a_url_is_a_request(self) -> None:
        log = squid("CONNECT", "krishiv.ai:443") + "\n" + squid("-", "http://evil.example/")
        self.assertEqual(
            egress_check.egress_findings(ALLOWED, log), ["egress to evil.example:80 (proxy log line 2, -)"]
        )

    def test_empty_log_fails(self) -> None:
        for log in ("", "\n\n"):
            with self.subTest(log=log):
                self.assertEqual(
                    egress_check.egress_findings(ALLOWED, log), ["the proxy logged no request: it was not in the path"]
                )


class Telemetry(unittest.TestCase):
    def test_off(self) -> None:
        transcript = "\n".join(
            [status(telemetry="off"), "not json", json.dumps({"kind": "page"}), status(telemetry="off")]
        )
        self.assertEqual(egress_check.telemetry_findings(transcript), [])

    def test_other_values_and_missing(self) -> None:
        transcript = "\n".join([status(telemetry="off"), status(telemetry="on"), status()])
        self.assertEqual(
            egress_check.telemetry_findings(transcript),
            ['status line 2: telemetry is "on", not "off"', 'status line 3: telemetry is null, not "off"'],
        )

    def test_no_status_line(self) -> None:
        transcript = json.dumps({"kind": "command", "stdout": '{"ready":true}\n[1]'}) + "\n" + json.dumps([1])
        self.assertEqual(
            egress_check.telemetry_findings(transcript), ["no `krishiv status --json` line in the transcript"]
        )

    def test_only_command_output_counts(self) -> None:
        transcript = json.dumps({"kind": "mcp", "answer": {"setup": "done", "telemetry": "off"}})
        self.assertEqual(len(egress_check.telemetry_findings(transcript)), 1)


class Main(unittest.TestCase):
    def run_main(self, args: list[str]) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = egress_check.main(args)
        return code, out.getvalue(), err.getvalue()

    def test_exit_codes(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder)
            manifest, template = base / "install.sh", base / "template.sh"
            manifest.write_text(MANIFEST, encoding="utf-8")
            template.write_text(TEMPLATE, encoding="utf-8")
            good, bad = base / "good.log", base / "bad.log"
            good.write_text(
                squid("CONNECT", "krishiv.ai:443") + "\n" + squid("-", "error:invalid-request", "NONE_NONE/000") + "\n",
                encoding="utf-8",
            )
            bad.write_text(squid("CONNECT", "evil.example:443") + "\n", encoding="utf-8")
            off, on = base / "off.jsonl", base / "on.jsonl"
            off.write_text(status(telemetry="off") + "\n", encoding="utf-8")
            on.write_text(status(telemetry="local") + "\n", encoding="utf-8")

            code, out, _ = self.run_main([str(manifest), str(good), "--transcript", str(off)])
            self.assertEqual(
                (code, out),
                (0, f"egress ok: 1 requests to {len(ALLOWED)} allowed destinations, 1 connections with no request\n"),
            )

            code, _, err = self.run_main([str(manifest), str(bad), "--transcript", str(on)])
            self.assertEqual(code, 1)
            self.assertEqual(
                err,
                'egress to evil.example:443 (proxy log line 1, CONNECT)\nstatus line 1: telemetry is "local", not "off"\n',
            )

            code, _, err = self.run_main([str(template), str(good), "--transcript", str(off)])
            self.assertEqual(code, 2)
            self.assertTrue(err.startswith("egress_check: the manifest is not rendered: "))
            self.assertEqual(self.run_main([str(manifest), str(base / "missing"), "--transcript", str(off)])[0], 2)
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                egress_check.main([str(manifest), str(good)])


if __name__ == "__main__":
    unittest.main()
