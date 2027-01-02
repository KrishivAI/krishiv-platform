// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

// The tabs of a person share one editing hold, so only the last of them may give it back. Web Locks keep the
// count: the browser frees a closed tab's locks, and no storage is needed.
const EDIT = "krishiv.notebook.edit.";
/** Held beside EDIT while the hold came from another device: no tab here then gives it back. */
const AWAY = "krishiv.notebook.away.";
/** Tabs join one at a time, so that each sees what the one before found. */
const JOIN = "krishiv.notebook.join.";

/** One tab's part in editing one file. A browser without Web Locks gives nothing back: the hold lapses. */
export class EditHold {
  private drops: (() => Promise<unknown>)[] = [];
  private away = false;

  constructor(private readonly file: string) {}

  /**
   * This tab is about to ask to edit. Waits while another tab gives the hold back, so the ticket asked for next
   * is not undone by that. `heldElsewhere` is asked only by the first tab here.
   */
  async join(heldElsewhere: () => Promise<boolean>): Promise<void> {
    const locks = lockManager();
    if (!locks || this.drops.length > 0) return;
    await locks.request(JOIN + this.file, async () => {
      await this.share(locks, EDIT + this.file);
      const { held = [] } = await locks.query();
      const first = held.filter((l) => l.name === EDIT + this.file).length === 1;
      this.away = held.some((l) => l.name === AWAY + this.file) || (first && (await heldElsewhere()));
      if (this.away) await this.share(locks, AWAY + this.file);
    });
  }

  /** This tab does not edit after all, or no longer: nothing is given back. */
  async drop(): Promise<void> {
    const drops = this.drops;
    this.drops = [];
    await Promise.all(drops.map((d) => d()));
  }

  /** This tab stops editing. `giveBack` runs when no tab or device of the person uses the hold, and tabs wait for it. */
  async leave(giveBack: () => Promise<void>): Promise<void> {
    const locks = lockManager();
    if (!locks || this.drops.length === 0) return;
    const away = this.away;
    await this.drop();
    if (away) return;
    await locks.request(EDIT + this.file, { ifAvailable: true }, async (alone) => {
      if (alone) await giveBack();
    });
  }

  /** Takes the shared lock `name`; returns once it is held. */
  private share(locks: LockManager, name: string): Promise<void> {
    return new Promise((granted) => {
      let free = (): void => {};
      const done = locks.request(name, { mode: "shared" }, () => {
        const held = new Promise<void>((resolve) => (free = resolve));
        granted();
        return held;
      });
      this.drops.push(() => {
        free();
        return done;
      });
    });
  }
}

/** Absent outside a secure context. */
const lockManager = (): LockManager | undefined => (navigator as Partial<Navigator>).locks;
