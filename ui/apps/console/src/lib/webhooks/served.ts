// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server can make a webhook and send to it. Its routes answer, but a create needs a store for
// the signing secret and answers 503 without one, and no process starts the sender. Until both are there, the
// workspace's settings offer no way to the webhooks page. Set this to `true` in the change that adds them.
export const WEBHOOKS_SERVED: boolean = false;
