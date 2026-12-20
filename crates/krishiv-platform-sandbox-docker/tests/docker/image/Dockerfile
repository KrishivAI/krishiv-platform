# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The image of the sandboxes in the tests. The tests put the two programs next to this file.
FROM python:3.13-slim@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
COPY agent files proxy /opt/krishiv/
RUN mkdir /srv/real && ln -s /srv/real /srv/link
