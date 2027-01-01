# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The image of the sandboxes in the tests. The tests put the two programs next to this file.
FROM python:3.13-slim@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
# Under coverage the programs write a profile when they end. The root is read-only, and the complaint about that
# would be in the container's output, which the backend reads as the agent's answer.
ENV LLVM_PROFILE_FILE=/dev/null
COPY agent files proxy /opt/krishiv/
RUN mkdir /srv/real && ln -s /srv/real /srv/link
# Not root by default; the backend sets the user of each container itself (`container_body`).
USER 65534:65534
