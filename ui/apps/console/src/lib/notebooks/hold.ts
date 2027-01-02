// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { editTabs, rememberEditTab } from "#lib/prefs.ts";

/** An entry older than the server keeps a hold nobody renews is of a tab that is gone. */
const LAPSE_MS = 120_000;

/**
 * The tabs of this browser that edit one file. The tabs of a person share one hold, so only the last of them may
 * give it back. Each writes its entry before it asks to edit: two that open at once then see each other.
 * Synchronous, since a tab that closes has no time to wait.
 */
export class EditTabs {
  private readonly tab = crypto.randomUUID();

  constructor(private readonly file: string) {}

  /** This tab edits, or is about to; said again with each renewal. */
  mark(): void {
    rememberEditTab(this.file, this.tab, Date.now());
  }

  drop(): void {
    rememberEditTab(this.file, this.tab, null);
  }

  /** Another tab edits the file. */
  others(): boolean {
    return editTabs(this.file).some(([tab, at]) => tab !== this.tab && Date.now() - at < LAPSE_MS);
  }
}
