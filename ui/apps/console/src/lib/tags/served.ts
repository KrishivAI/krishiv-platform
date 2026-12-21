// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers the governed tags' routes (`GET|POST /api/v1/w/{ws}/tags`,
// `GET|PATCH|DELETE /api/v1/w/{ws}/tags/{tag}`, `GET …/tags/{tag}/assignments` and
// `PUT|DELETE /api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}`). Until it does, the workspace's settings offer no way to
// the tags page.
// Set this to `true` in the change that takes them from the server's own openapi.json;
// `src/lib/api/served.test.ts` lists the routes until then.
export const TAGS_SERVED: boolean = false;
