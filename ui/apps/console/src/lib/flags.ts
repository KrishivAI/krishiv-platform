// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The feature flags of the workspace on screen: `{#if $flags.new_editor}`. The workspace layout fills the store;
// until the read answers, when it fails and outside a workspace every flag is off. A flag only chooses what is
// shown: what a person may do is always the server's decision.
import { readonly, writable, type Readable } from "svelte/store";
import type { components } from "#lib/api/schema.gen.ts";

export type Flags = Readonly<Record<string, components["schemas"]["FlagValue"] | undefined>>;

const NONE: Flags = Object.freeze({});
const held = writable<Flags>(NONE);

export const flags: Readable<Flags> = readonly(held);

/** Puts the values of the workspace opened in the store; `undefined` turns every flag off. */
export const setFlags = (values: Flags | undefined): void => held.set(values ?? NONE);
