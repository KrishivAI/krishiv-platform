// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The dataset whose panel is open is in the address, so a link and the Back button reach it.
import { tabHref } from "#lib/ui/tabs.ts";

export const pickedDataset = (url: { searchParams: { get(name: string): string | null } }): string | undefined =>
  url.searchParams.get("dataset") || undefined;

/** This page with the panel of `name`, or with no panel. */
export const datasetHref = (url: { pathname: string; search: string }, name = ""): string =>
  tabHref(url, name, "", [], "dataset");
