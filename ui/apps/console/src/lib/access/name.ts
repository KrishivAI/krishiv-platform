// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Apart from the access page's model, whose texts and queries a list of names does not need.

/** A principal's name where the answer carries one, else its id. */
export const nameOf = (p: { id: string; name?: string | undefined }): string => p.name ?? p.id;
