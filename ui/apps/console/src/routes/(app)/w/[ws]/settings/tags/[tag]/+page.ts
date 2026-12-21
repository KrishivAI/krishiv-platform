// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release's server answers the tags routes (`TAGS_SERVED`), a direct visit is the console's
// not-found page: the page never mounts, so nothing asks the unserved `GET /w/{ws}/tags/{tag}`.
import { error } from "@sveltejs/kit";
import { TAGS_SERVED } from "#lib/tags/served.ts";

export function load(): void {
  if (!TAGS_SERVED) error(404);
}
