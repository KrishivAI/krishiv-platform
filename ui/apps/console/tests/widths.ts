// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A part of a page that opens on a press (a dialog, a panel) is not in u6's page gates. `fitsEverywhere` checks it
// while it is open, light and dark, at every screen size the console supports.
import AxeBuilder from "@axe-core/playwright";
import { expect, type Locator, type Page } from "@playwright/test";

const SIZES = [
  [360, 780],
  [390, 844],
  [768, 1024],
  [1024, 768],
  [1280, 800],
  [1440, 900],
  [1920, 1080],
  [2560, 1440],
  [3440, 1440],
  [3840, 1600],
  [5120, 1440],
] as const;

/** What does not fit in `part`, which is open: outside the screen's sides, text cut off, two texts over each other. */
function partProblems(part: Locator): Promise<string[]> {
  return part.evaluate((root) => {
    const out: string[] = [];
    const wide = document.documentElement;
    if (wide.scrollWidth > wide.clientWidth) out.push(`scrolls sideways: ${wide.scrollWidth} > ${wide.clientWidth}`);
    const texts: { el: Element; r: DOMRect; row: Element | null | undefined; seen: DOMRect }[] = [];
    // A long form's buttons stay at the bottom of the window and it scrolls under them (FormPage, the job form): no fault.
    // At the end of the page the bar ends with its form, and lies over nothing.
    // A page's main button on a phone stands in a bar above the menu, and the page ends above it.
    // So does a page over its bar of buttons on a phone (PageHead's `bar`), until the page is at its end.
    const pinned = (el: Element) => {
      if (el.closest(".o-bar")) return true;
      const head = el.closest(".actions--bar");
      if (head && getComputedStyle(head).position === "fixed")
        return wide.scrollHeight - wide.scrollTop > wide.clientHeight + 1;
      const bar = el.closest(".k-formpage-actions, .jb-actions");
      const form = bar?.closest("form");
      return !!bar && !!form && form.getBoundingClientRect().bottom > bar.getBoundingClientRect().bottom + 1;
    };
    /** The top and bottom of `el` that show beside `other`: a part that scrolls hides the rest from what is outside it. */
    const shown = (el: Element, r: DOMRect, other: Element) => {
      let { top, bottom } = r;
      for (let up = el.parentElement; up && root.contains(up) && !up.contains(other); up = up.parentElement) {
        if (!["auto", "scroll"].includes(getComputedStyle(up).overflowY)) continue;
        const box = up.getBoundingClientRect();
        top = Math.max(top, box.top);
        bottom = Math.min(bottom, box.bottom);
      }
      return { top, bottom };
    };
    for (const el of [root, ...root.querySelectorAll("*")]) {
      const r = el.getBoundingClientRect();
      if (!el.checkVisibility({ visibilityProperty: true }) || (r.width <= 1 && r.height <= 1)) continue;
      const name = `${el.tagName} "${el.textContent?.trim().slice(0, 40)}"`;
      // A page's tabs, and its steps back on a phone, scroll sideways in their row; the row itself must be on the screen.
      const strip = el.parentElement?.closest(".k-page-tabs, .k-crumbs");
      if (!strip && (r.left < -0.5 || r.right > wide.clientWidth + 0.5))
        out.push(`off-screen: ${name} ${r.left}-${r.right}`);
      const s = getComputedStyle(el);
      const clips = (o: string) => o === "hidden" || o === "clip";
      if (
        (el.scrollWidth > el.clientWidth + 1 && (clips(s.overflowX) || s.textOverflow === "ellipsis")) ||
        (el.scrollHeight > el.clientHeight + 1 && clips(s.overflowY))
      )
        out.push(`clipped: ${name}`);
      if ([...el.childNodes].some((n) => n.nodeType === Node.TEXT_NODE && n.textContent?.trim())) {
        // A tab that its row has scrolled out of sight lies over nothing.
        // Two tabs of one row can be scrolled into sight together, so they are compared as they are laid out.
        const row = strip?.getBoundingClientRect();
        const left = Math.max(r.left, row?.left ?? r.left);
        const right = Math.min(r.right, row?.right ?? r.right);
        const seen = new DOMRect(left, r.top, Math.max(0, right - left), r.height);
        for (const t of texts) {
          if (t.el.contains(el) || pinned(t.el) !== pinned(el)) continue;
          const sameRow = strip && t.row === strip;
          const [p, q] = sameRow ? [t.r, r] : [t.seen, seen];
          if (!p.width || !q.width || p.left >= q.right - 0.5 || q.left >= p.right - 0.5) continue;
          const [a, b] = [shown(t.el, t.r, el), shown(el, r, t.el)];
          if (Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5)
            out.push(`overlap: "${t.el.textContent?.trim().slice(0, 30)}" / ${name}`);
        }
        texts.push({ el, r, row: strip, seen });
      }
    }
    return out;
  });
}

/** `modal`: a dialog, which must also be whole between the top and the bottom of the screen, and in its middle.
 *  `from`: the narrowest screen the part is on. The page is left at the size it had. */
export async function fitsEverywhere(page: Page, part: Locator, { modal = false, from = 0 } = {}): Promise<void> {
  const inks = new Set<string>();
  const before = page.viewportSize();
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    for (const [width, height] of SIZES) {
      if (width < from) continue;
      const at = `${colorScheme} ${width}x${height}`;
      await page.setViewportSize({ width, height });
      await expect(part, at).toBeVisible();
      // The columns of some pages are chosen in script, which redraws just after the size changes; a real fault stays.
      await expect.poll(() => partProblems(part), { message: at, timeout: 2000 }).toEqual([]);
      if (modal) {
        const box = await part.boundingBox();
        expect(box, at).not.toBeNull();
        if (!box) continue;
        expect(box.y, at).toBeGreaterThanOrEqual(0);
        expect(box.y + box.height, at).toBeLessThanOrEqual(height);
        expect(Math.abs(box.x + box.width / 2 - width / 2), at).toBeLessThanOrEqual(1);
      }
    }
    inks.add(await part.evaluate((el) => getComputedStyle(el).color));
    const { violations } = await new AxeBuilder({ page })
      .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"])
      .analyze();
    expect(
      violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`),
      colorScheme,
    ).toEqual([]);
  }
  if (before) await page.setViewportSize(before);
  expect(inks.size, "light and dark are drawn differently").toBe(2);
}
