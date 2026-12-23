// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers the Git working-copy routes (`/api/v1/w/{ws}/git-copies`). Their shapes are
// the console's proposal (NB2-6 serves them), so a notebook's page offers no Git panel yet. Set this to `true` in the
// change that mounts the handlers; `src/lib/api/served.test.ts` fails while the two disagree.
export const GIT_SERVED: boolean = false;
