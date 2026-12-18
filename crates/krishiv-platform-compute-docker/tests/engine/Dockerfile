# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The docker backend's test engine (tests/docker.rs builds it).
FROM python:3.13-slim@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
COPY engine.py /engine.py
# Not root by default; tests/docker.rs sets the user of each member itself.
USER 65534:65534
ENTRYPOINT ["python3", "-u", "/engine.py"]
