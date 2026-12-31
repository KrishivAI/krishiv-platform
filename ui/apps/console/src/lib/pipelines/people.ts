// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Who owns or saved a pipeline. Apart from text.ts, so the list does not load the words of the other pages.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/pipelines-list.ts";

type Principal = components["schemas"]["PipelinePrincipal"];

const isMe = (p: Principal, me: string | undefined) => p.kind === "person" && p.id === me;

export const principalText = (p: Principal, me: string | undefined): string => (isMe(p, me) ? m.you() : p.name || p.id);
/** Inside a sentence: "started by you". */
export const principalInside = (p: Principal, me: string | undefined): string =>
  isMe(p, me) ? m.youInside() : p.name || p.id;
