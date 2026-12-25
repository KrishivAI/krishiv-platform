// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The address in the browser's bar. `goto(…, { shallow: true })` changes the bar and leaves `page.url` as it was, so a
// page that keeps its state in the address with a shallow step reads it here, and builds the next address from it.
import { page } from "$app/state";

export const shownUrl = (): typeof page.url => page.shallow?.url ?? page.url;
