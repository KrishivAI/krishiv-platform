// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's Git works. The server mounts the working-copy routes (`/api/v1/w/{ws}/git-copies`), but no
// copy can be made yet: there are no secrets, and no runner for an operation (platformd's `git_mount.rs`). So a
// notebook's page offers no Git panel. Set this to `true` in the change that brings both (NB2-6).
export const GIT_SERVED: boolean = false;
