// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// When somebody was last seen, or why they cannot be: the one line about a person, in the list and on their page.
import * as m from "#lib/i18n/gen/personseen.ts";
import { momentText } from "#lib/moment.ts";
import { stateWord, type Person } from "./state.ts";

export function seenText(p: Person, now: number): string {
  if (p.state !== "active") return stateWord(p.state).toLocaleLowerCase();
  if (p.needs_reset) return m.needsReset();
  return p.last_sign_in_at ? m.signedIn({ when: momentText(p.last_sign_in_at, now) }) : m.neverSignedIn();
}
