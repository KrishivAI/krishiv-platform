// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// U6's page gates on every page, against the built files under the production header: at 4 widths x 2 themes, no
// sideways scroll, nothing off-screen, clipped or overlapping, axe WCAG 2.0-2.2 A and AA, no CSP violation or
// console error, touch targets at 390; long text (the en-XA pseudo-locale) at 390 and 1440 with the same layout
// checks; every other supported screen size, phone to 32:9, with the page filling its area (`SCREENS`); keyboard focus
// that reaches every control in order, visibly, and leaves the page after the last; no animation under reduced motion.
// An installation with one workspace never says its name on any page.
// A new page is added to its area's own `u6-<area>.spec.ts` with the number of controls it has (a radio group counts
// once); a new area gets a file of its own. This file holds no pages, so two features never edit the same list.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { NOW, ONE_WORKSPACE, stubApi, WORKSPACE, type Overrides } from "./stubs";

// `longReady`: the heading under the pseudo-locale when it is data (a compute's name), not a message.
// `part`: a lazily loaded part of the page (`Lazy`), as a selector of its heading: its chunk is no stubbed call, so
// `stubs.idle()` alone may come before it shows.
// `then`: what the person does to reach a view that no address opens; `part` is then in that view.
type GatedPage = {
  path: string;
  ready: string | RegExp;
  longReady?: string | RegExp;
  controls: number;
  part?: string;
  overrides?: Overrides;
  then?: (page: Page) => Promise<void>;
};
const WIDTHS = [390, 768, 1024, 1440];
// The other supported screens, from the narrowest phone to 32:9. Colours and names do not change with the size, so axe
// runs at WIDTHS only.
const PHONE: [number, number] = [360, 800];
const SCREENS: [number, number][] = [
  [1280, 800],
  [1920, 1080],
  [2560, 1440],
  [3440, 1440],
  [3840, 1600],
  [5120, 1440],
];
const LONG_TEXT_WIDTHS = [390, 1440];
const THEMES = ["light", "dark"] as const;
const MIN_TARGET = 40; // U6: a control under 40 px fails (44 px goal)
const PSEUDO = /^\[.*\]$/;
// The name of the only workspace, as a word of its own.
const NAME = new RegExp(`(?<![\\w/.@-])${WORKSPACE.name}(?![\\w/.@-])`);

async function open(
  page: Page,
  path: string,
  ready: string | RegExp,
  overrides?: Overrides,
  part?: string,
  then?: (page: Page) => Promise<void>,
): Promise<string[]> {
  const problems: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") problems.push(`console: ${m.text()} ${m.location().url}`);
  });
  page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (e) =>
      console.error(`CSP ${e.violatedDirective} ${e.blockedURI}`),
    );
  });
  // The stubs' times are written against NOW; a live clock would change labels (an expiry, "Today") by the day.
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(ready);
  if (then) await then(page);
  if (part) await expect(page.locator(part)).toBeVisible();
  await stubs.idle();
  return problems;
}

/** Sideways scroll, off-screen, clipped text, and text boxes that overlap one another. */
async function layoutProblems(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    const doc = document.documentElement;
    if (doc.scrollWidth > doc.clientWidth) out.push(`scrolls sideways: ${doc.scrollWidth} > ${doc.clientWidth}`);
    const texts: { el: HTMLElement; r: DOMRect }[] = [];
    // A form's bar of buttons stays at the bottom edge while the form scrolls under it (sticky, with a solid
    // background): the text it covers is a scroll away, so it is no overlap. So does the menu of a phone (fixed), and
    // a page's bar of buttons that stands on that menu. Two texts in the same bar still are.
    const menu = document.querySelector<HTMLElement>(".k-nav");
    const menuTop =
      menu && getComputedStyle(menu).position === "fixed" ? menu.getBoundingClientRect().top : window.innerHeight;
    const bottomBar = (el: HTMLElement): HTMLElement | null => {
      for (let e: HTMLElement | null = el; e; e = e.parentElement) {
        const s = getComputedStyle(e);
        const fixed = s.position === "fixed" && e.getBoundingClientRect().bottom >= menuTop - 1;
        if (
          (fixed || (s.position === "sticky" && s.bottom !== "auto")) &&
          !/^rgba\(.*, 0(\.\d+)?\)$|^transparent$/.test(s.backgroundColor)
        )
          return e;
      }
      return null;
    };
    for (const el of document.querySelectorAll<HTMLElement>("body *")) {
      if (el.id === "svelte-announcer" || el.closest("#svelte-announcer")) continue;
      const r = el.getBoundingClientRect();
      if (r.width === 0) continue;
      // Hidden (a closed drawer) or visually hidden for screen readers only (1 px, `sr-only`): not laid out text.
      if (!el.checkVisibility({ visibilityProperty: true }) || (r.width <= 1 && r.height <= 1)) continue;
      // A page's tabs stay in one row that scrolls sideways where they do not fit: the row must be on the screen, and
      // the open tab in it; the others are a swipe or a Tab away.
      const strip = el.parentElement?.closest(".k-page-tabs");
      const open = el.closest('.k-page-tabs [aria-current="page"]');
      if ((!strip || open) && (r.right > doc.clientWidth + 0.5 || r.left < -0.5))
        out.push(`off-screen: ${el.tagName} ${r.left}-${r.right}`);
      const s = getComputedStyle(el);
      // `hidden` and `clip` both clip, on either axis.
      const clips = (o: string) => o === "hidden" || o === "clip";
      if (
        (el.scrollWidth > el.clientWidth + 1 && (clips(s.overflowX) || s.textOverflow === "ellipsis")) ||
        (el.scrollHeight > el.clientHeight + 1 && clips(s.overflowY))
      )
        out.push(`clipped text: ${el.tagName} "${el.textContent?.slice(0, 40)}"`);
      if ([...el.childNodes].some((n) => n.nodeType === Node.TEXT_NODE && n.textContent?.trim())) texts.push({ el, r });
    }
    // A long form's buttons stay at the bottom of the window and the form scrolls under them (FormPage): not a fault.
    // parts.spec.ts checks that a field with the focus is clear of them.
    // At the end of the page the bar ends with its form, and lies over nothing.
    const pinned = (el: Element) => {
      const bar = el.closest(".k-formpage-actions");
      const form = bar?.closest("form");
      return !!bar && !!form && form.getBoundingClientRect().bottom > bar.getBoundingClientRect().bottom + 1;
    };
    for (let i = 0; i < texts.length; i++) {
      for (let j = i + 1; j < texts.length; j++) {
        const a = texts[i];
        const b = texts[j];
        if (!a || !b || a.el.contains(b.el) || b.el.contains(a.el) || pinned(a.el) !== pinned(b.el)) continue;
        const overlap =
          a.r.left < b.r.right - 0.5 &&
          b.r.left < a.r.right - 0.5 &&
          a.r.top < b.r.bottom - 0.5 &&
          b.r.top < a.r.bottom - 0.5;
        if (overlap && bottomBar(a.el) === bottomBar(b.el))
          out.push(
            `overlap: ${a.el.tagName} "${a.el.textContent?.slice(0, 30)}" / ${b.el.tagName} "${b.el.textContent?.slice(0, 30)}"`,
          );
      }
    }
    return out;
  });
}

/** On any screen: the page as wide as its area, up to the 2488 px it may have, and always in the middle of it (a sign-in
 *  page too); the top bar's search in the middle
 *  of the window, tabs in one row, lines that can be read. */
async function screenProblems(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    const visible = (el: Element) => el.checkVisibility({ visibilityProperty: true });
    const pages = [...document.querySelectorAll<HTMLElement>(".k-page, main.auth > *")].filter(visible);
    if (pages.length === 0) out.push("no page to measure");
    for (const el of pages) {
      const r = el.getBoundingClientRect();
      let around = el.parentElement;
      // An element with `display: contents` has no box of its own.
      while (around && getComputedStyle(around).display === "contents") around = around.parentElement;
      const area = around?.getBoundingClientRect();
      if (!area) continue;
      const left = r.left - area.left;
      const right = area.right - r.right;
      if (el.matches(".k-page") && Math.max(left, right) > 8 && r.width < 2488)
        out.push(`leaves room: ${el.className} ${left} left, ${right} right`);
      else if (Math.abs(left - right) > 8) out.push(`off-centre: ${el.className} ${left} left, ${right} right`);
    }
    // Below 1024 px the search is an icon among the bar's other buttons.
    const search = document.querySelector<HTMLElement>(".k-top > .k-search");
    if (search && visible(search) && window.innerWidth >= 1024) {
      const r = search.getBoundingClientRect();
      const off = (r.left + r.right) / 2 - document.documentElement.clientWidth / 2;
      if (Math.abs(off) > 1) out.push(`search ${off} px from the middle of the window`);
    }
    for (const row of document.querySelectorAll<HTMLElement>("[role=tablist], .k-tabs")) {
      // Known: a compute's tabs do not fit one row of a phone and wrap there (computes.css), until they are redrawn.
      if (row.matches(".c-tabs") && window.innerWidth < 768) continue;
      const tabs = [...row.children].filter(visible).map((e) => e.getBoundingClientRect());
      const first = tabs[0];
      // Known too: a table's tabs take a second row on a phone once Lineage is one of them, never a third.
      const two = row.matches(".o-tabs") && row.querySelector("#tab-lineage") !== null && window.innerWidth < 768;
      const last = (two && first && tabs.find((t) => t.top >= first.bottom - 1)) || first;
      if (last && tabs.some((t) => t.top >= last.bottom - 1)) out.push(`tabs wrap: ${row.className}`);
    }
    for (const p of document.querySelectorAll<HTMLElement>("main p")) {
      if (!visible(p)) continue;
      const text = document.createRange();
      text.selectNodeContents(p);
      const widest = Math.max(0, ...[...text.getClientRects()].map((r) => r.width));
      // A character of the console's font is about half its size wide.
      const characters = Math.round(widest / (parseFloat(getComputedStyle(p).fontSize) / 2));
      if (characters > 100) out.push(`long line: ${characters} characters "${p.textContent?.trim().slice(0, 40)}"`);
    }
    return out;
  });
}

type Violation = Awaited<ReturnType<AxeBuilder["analyze"]>>["violations"][number];

/** Axe's findings as text. axe measures the part of a control that shows, so one half under a form's sticky bar of
 *  buttons is too small where the page happens to be scrolled: each is measured again in the middle of the screen,
 *  where nothing covers it, and stays a finding when it is too small there too. */
async function violations(page: Page, found: Violation[]): Promise<string[]> {
  const out: string[] = [];
  for (const v of found) {
    for (const n of v.nodes) {
      const target = n.target.join(" ");
      if (v.id === "target-size") {
        await page.locator(target).evaluate((el) => el.scrollIntoView({ block: "center" }));
        const again = await new AxeBuilder({ page }).include(target).withRules(["target-size"]).analyze();
        await page.evaluate(() => window.scrollTo(0, 0));
        if (again.violations.length === 0) continue;
      }
      out.push(`${v.id}: ${target}`);
    }
  }
  return out;
}

/** Resizes the window and waits until the page was told: `innerWidth` is new a frame or two before the `resize` event,
 *  and until then no listener or observer of the page has seen the new size. */
async function resize(page: Page, width: number, height: number): Promise<void> {
  const now = page.viewportSize();
  if (now?.width === width && now.height === height) return;
  const told = await page.evaluateHandle(() => ({
    resize: new Promise<void>((done) => addEventListener("resize", () => done(), { once: true })),
  }));
  await page.setViewportSize({ width, height });
  await told.evaluate((t) => t.resize);
}

export function pageGates(pages: GatedPage[]): void {
  for (const { path, ready, longReady, controls, part, overrides, then } of pages) {
    for (const theme of THEMES) {
      // Loaded once as a phone and once as a desktop (some pages choose what is open when they load), then resized.
      for (const sizes of [[PHONE], SCREENS]) {
        const [first = PHONE] = sizes;
        test.describe(`${path} ${theme} screens from ${first[0]}`, () => {
          test.use({ viewport: { width: first[0], height: first[1] }, colorScheme: theme });
          test("nothing off-screen, clipped or overlapping; the page fills its area", async ({ page }) => {
            const problems = await open(page, path, ready, overrides, part, then);
            for (const [width, height] of sizes) {
              await resize(page, width, height);
              // Two frames: the resize's own layout, then what a resize listener changed.
              await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
              expect([...(await layoutProblems(page)), ...(await screenProblems(page))], `${width}x${height}`).toEqual(
                [],
              );
            }
            expect(problems).toEqual([]);
          });
        });
      }
    }

    for (const theme of THEMES) {
      for (const width of WIDTHS) {
        test.describe(`${path} ${theme} ${width}`, () => {
          test.use({ viewport: { width, height: 900 }, colorScheme: theme });

          test("layout, accessibility and policy", async ({ page }) => {
            const problems = await open(page, path, ready, overrides, part, then);
            expect(await layoutProblems(page)).toEqual([]);
            const axe = await new AxeBuilder({ page })
              .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"])
              .analyze();
            expect(await violations(page, axe.violations)).toEqual([]);
            if (width === 390) {
              const small = await page.evaluate((min) => {
                const out: string[] = [];
                for (const el of document.querySelectorAll<HTMLElement>(
                  "a[href], button, input, select, textarea, summary, [role=button]",
                )) {
                  if (!el.checkVisibility({ visibilityProperty: true })) continue; // a closed dialog or drawer
                  // A radio, checkbox or file input inside its label is pressed through the label: that is its target.
                  // A list row's link covers its whole row (`ListRow`).
                  const box =
                    el instanceof HTMLInputElement &&
                    (el.type === "radio" || el.type === "checkbox" || el.type === "file")
                      ? (el.closest("label") ?? el)
                      : el.matches(".k-item--link .name")
                        ? (el.closest("li") ?? el)
                        : el;
                  const r = box.getBoundingClientRect();
                  if (r.width < min || r.height < min)
                    out.push(`${el.tagName} "${el.textContent?.trim()}" ${r.width}x${r.height}`);
                }
                return out;
              }, MIN_TARGET);
              expect(small).toEqual([]);
              // iOS Safari zooms the page when a field with text under 16px gets the focus (UAT-PM-8). A read-only one is not
              // typed in and stays small (ui.css).
              const zooms = await page.evaluate(() => {
                const noText = ["checkbox", "radio", "file", "range", "color", "hidden", "submit", "button"];
                return [...document.querySelectorAll<HTMLElement>("input, select, textarea, .cm-content")]
                  .filter((el) => el.checkVisibility({ visibilityProperty: true }))
                  .filter((el) => !(el instanceof HTMLInputElement && (el.readOnly || noText.includes(el.type))))
                  .filter((el) => parseFloat(getComputedStyle(el).fontSize) < 16)
                  .map((el) => `${el.tagName} "${el.id || el.className}" ${getComputedStyle(el).fontSize}`);
              });
              expect(zooms).toEqual([]);
            }
            expect(problems).toEqual([]);
          });
        });
      }
    }

    for (const width of LONG_TEXT_WIDTHS) {
      test.describe(`${path} long text ${width}`, () => {
        test.use({ viewport: { width, height: 900 }, locale: "en-XA" });
        test("the pseudo-locale fits: no clipping, overlap or sideways scroll", async ({ page }) => {
          const problems = await open(page, path, longReady ?? PSEUDO, overrides, part, then);
          expect(await layoutProblems(page)).toEqual([]);
          expect(problems).toEqual([]);
        });
      });
    }

    test(`${path} keyboard: every control in order, visibly, then out of the page`, async ({ page }) => {
      await open(page, path, ready, overrides, part, then);
      let focusable: string[] = [];
      // What a list loads late (the settings a person may open) is there before the count is right.
      await expect(async () => {
        focusable = await page.evaluate(() => {
          const CONTROL = "a[href], button, input, select, textarea, summary, [tabindex]";
          // A shadow host whose content takes the focus (the SQL editor's CodeMirror, UI16) is one stop of its own.
          const els = [...document.querySelectorAll<HTMLElement>("*")].filter(
            (e) => e.matches(CONTROL) || !!e.shadowRoot?.querySelector('[contenteditable="true"], [tabindex]'),
          );
          return (
            els
              .filter((e) => (e.shadowRoot || e.tabIndex >= 0) && !e.hasAttribute("disabled") && e.checkVisibility())
              // What is inert takes no focus (a dashboard's panels while it is being changed).
              .filter((e) => !e.closest("[inert]"))
              // A radio group is one stop: its checked radio, or the first while none is (arrow keys move inside it).
              .filter((e) => {
                if (!(e instanceof HTMLInputElement && e.type === "radio" && e.name)) return true;
                const group = `input[type=radio][name="${e.name}"]`;
                return e === (document.querySelector(`${group}:checked`) ?? document.querySelector(group));
              })
              .map((e, i) => {
                e.dataset.kbIndex = String(i);
                return `${e.tagName.toLowerCase()} ${e.ariaLabel ?? e.textContent.trim().slice(0, 40)}`;
              })
          );
        });
        expect(focusable, focusable.join("\n")).toHaveLength(controls);
      }).toPass({ timeout: 10_000 });
      const seen: string[] = [];
      // The ring is what focus changes: each stop's outline and shadow (and those of the frames around a shadow host's
      // editable content, up to the host) are read before the Tab and after it. A shadow that is always there is no ring.
      type Ring = { on: boolean; key: string };
      type RingWindow = { __ring: (e: Element) => Ring[] };
      await page.evaluate(() => {
        const sig = (e: Element, part?: string): Ring => {
          const s = getComputedStyle(e, part);
          return {
            on: (s.outlineStyle !== "none" && parseFloat(s.outlineWidth) > 0) || s.boxShadow !== "none",
            key: [s.outlineStyle, s.outlineWidth, s.outlineColor, s.boxShadow].join("|"),
          };
        };
        (window as unknown as RingWindow).__ring = (el) => {
          const chain: Element[] = [el];
          let inner = el.shadowRoot?.querySelector('[contenteditable="true"], [tabindex]') ?? null;
          while (inner) {
            chain.push(inner);
            inner = inner.parentElement;
          }
          // A link or button that covers its row has the ring on what covers it.
          return [...chain.map((e) => sig(e)), sig(el, "::after")];
        };
      });
      for (let i = 0; i < focusable.length; i++) {
        const before = await page.evaluate((at) => {
          const el = document.querySelector(`[data-kb-index="${at}"]`);
          return el ? (window as unknown as RingWindow).__ring(el) : [];
        }, String(i));
        await page.keyboard.press("Tab");
        // A date or time field is one control with a stop for each of its parts (month, day, ...): go on to the next control.
        for (let part = 0; part < 8 && i > 0; part++) {
          const inside = await page.evaluate(
            (at) => {
              const el = document.activeElement;
              const parts = el instanceof HTMLInputElement && ["date", "datetime-local", "time"].includes(el.type);
              return parts && (el as HTMLElement).dataset.kbIndex === at;
            },
            String(i - 1),
          );
          if (!inside) break;
          await page.keyboard.press("Tab");
        }
        seen.push(
          await page.evaluate((prior) => {
            const el = document.activeElement as HTMLElement | null;
            if (!el || el === document.body) return "lost";
            const now = (window as unknown as RingWindow).__ring(el);
            const visible = now.some((r, j) => r.on && r.key !== prior[j]?.key);
            return visible ? (el.dataset.kbIndex ?? "unlisted") : `invisible ${el.tagName}`;
          }, before),
        );
      }
      expect(seen).toEqual(focusable.map((_, i) => String(i)));
      await page.keyboard.press("Tab");
      // One more Tab leaves the page (focus is not trapped and does not cycle inside it).
      expect(await page.evaluate(() => document.activeElement === document.body || !document.hasFocus())).toBe(true);
    });

    test.describe(`${path} reduced motion`, () => {
      test.use({ reducedMotion: "reduce" });
      test("no animation, from the first paint on", async ({ page }) => {
        // Recorded from before navigation: a short entrance animation would be over by the time the page is ready.
        // CSS animations and transitions fire start events; Svelte transitions and other script animations go
        // through Element.animate.
        await page.addInitScript(() => {
          const w = window as unknown as { __started: string[] };
          w.__started = [];
          for (const type of ["animationstart", "transitionstart"])
            document.addEventListener(type, (e) => w.__started.push(`${type} ${(e.target as Element).tagName}`), true);
          const animate = Element.prototype.animate;
          Element.prototype.animate = function (...args: Parameters<Element["animate"]>) {
            w.__started.push(`animate ${this.tagName}`);
            return animate.apply(this, args);
          };
        });
        await open(page, path, ready, overrides, part, then);
        const started = await page.evaluate(() => [
          ...(window as unknown as { __started: string[] }).__started,
          ...document.getAnimations().map((a) => `running ${a.constructor.name}`),
        ]);
        expect(started).toEqual([]);
      });
    });

    // Not in the title, the text, or a label or hint. `/` with no workspace has no name to say, and the pages that
    // manage workspaces are not there (`frame-workspaces.spec.ts`).
    if (path === "/" || path.startsWith("/org/workspaces")) continue;
    test(`${path} does not name the only workspace`, async ({ page }) => {
      // Before the list is answered no name is shown for any number of workspaces, so that would prove nothing.
      // A page without the top bar (sign-in, an invitation) reads no list.
      let listed = false;
      page.on("response", (r) => (listed ||= new URL(r.url()).pathname === "/api/v1/org/workspaces"));
      await open(page, path, ready, { ...overrides, ...ONE_WORKSPACE }, part, then);
      if ((await page.getByRole("banner").count()) > 0) await expect.poll(() => listed).toBe(true);
      const said = await page.evaluate(() => [
        document.title,
        ...[...document.querySelectorAll("body, body *")].flatMap((el) => [
          ...[...el.childNodes].filter((n) => n.nodeType === Node.TEXT_NODE).map((n) => n.textContent ?? ""),
          ...["aria-label", "title", "placeholder", "alt"].map((a) => el.getAttribute(a) ?? ""),
        ]),
      ]);
      expect(said.filter((t) => NAME.test(t))).toEqual([]);
      await expect(page.locator('a[href="/org/workspaces"]')).toHaveCount(0);
    });
  }
}
