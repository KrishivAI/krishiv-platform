# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# The docker backend's test engine (tests/docker.rs builds it).
FROM python:3.13-slim@sha256:7249d5587b78209a006dc4a3b5340678f84ea729239193aa559962cd8c1fce50
COPY engine.py /engine.py
# Not root by default; tests/docker.rs sets the user of each member itself.
USER 65534:65534
ENTRYPOINT ["python3", "-u", "/engine.py"]
