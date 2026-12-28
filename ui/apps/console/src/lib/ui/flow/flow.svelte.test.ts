// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import Graph from "./Graph.svelte";
import RunGrid from "./RunGrid.svelte";
import RunStrip from "./RunStrip.svelte";
import Timeline from "./Timeline.svelte";

const ok = { word: "Succeeded", tone: "ok" } as const;
const failed = { word: "Failed", tone: "err" } as const;
const running = { word: "Running", tone: "info", busy: true } as const;
const runs = Array.from({ length: 12 }, (_, i) => ({
  id: `r${i}`,
  title: `Run ${i}`,
  state: i === 1 ? failed : ok,
  href: `/runs/${i}`,
}));

let phone = false;
// jsdom has no layout and no media queries, and not every version of it has the first of these.
beforeAll(() => {
  window.matchMedia = (media) => Object.assign(new EventTarget(), { media, matches: phone }) as MediaQueryList;
  HTMLElement.prototype.checkVisibility = () => true;
});
// Vitest runs without globals here, so the library does not remove what a test rendered by itself.
afterEach(cleanup);

it("graph: the table names what a node runs after, with the rule, and what follows", () => {
  render(Graph, {
    nodes: [
      { id: "a", title: "extract", state: ok },
      { id: "b", title: "alert", state: failed },
    ],
    edges: [
      { from: "a", to: "b", label: "if any failed" },
      { from: "gone", to: "a" },
    ],
    label: "Tasks",
    nodeHead: "Task",
  });
  const rows = within(screen.getByRole("table", { hidden: true })).getAllByRole("row", { hidden: true });
  const cells = rows.slice(1).map((r) => [...r.children].map((c) => c.textContent?.trim()));
  expect(cells).toEqual([
    ["extract", "Succeeded", "gone", "alert (if any failed)"],
    ["alert", "Failed", "extract (if any failed)", "–"],
  ]);
});

it("graph: the table says the second line of a card too", () => {
  render(Graph, {
    nodes: [
      { id: "a", title: "orders", under: "Not in this pipeline" },
      { id: "b", title: "daily" },
    ],
    edges: [{ from: "a", to: "b" }],
    label: "Tables",
    nodeHead: "Table",
  });
  const heads = within(screen.getByRole("table", { hidden: true })).getAllByRole("rowheader", { hidden: true });
  expect(heads.map((h) => h.textContent?.trim().replace(/\s+/g, " "))).toEqual([
    "orders Not in this pipeline",
    "daily",
  ]);
});

it("graph: a card without a link is a button that selects", async () => {
  const onselect = vi.fn();
  const nodes = [
    { id: "a", title: "extract" },
    { id: "b", title: "clean", href: "/b" },
  ];
  render(Graph, { nodes, edges: [], label: "Tasks", nodeHead: "Task", selected: "a", onselect });
  const region = within(screen.getByRole("region", { name: "Tasks" }));
  const card = region.getByRole("button", { name: "extract" });
  expect(card.getAttribute("aria-pressed")).toBe("true");
  await fireEvent.click(card);
  expect(onselect).toHaveBeenCalledWith("a");
  expect(region.getByRole("link", { name: "clean" }).getAttribute("href")).toBe("/b");
});

it("graph: above 200 nodes the table opens first, and the graph is drawn when asked for", async () => {
  const nodes = Array.from({ length: 201 }, (_, i) => ({ id: `n${i}`, title: `node ${i}` }));
  const { rerender } = render(Graph, { nodes, edges: [], label: "Tasks", nodeHead: "Task" });
  expect(screen.queryByRole("region", { name: "Tasks" })).toBeNull();
  await fireEvent.click(screen.getByRole("button", { name: "Graph" }));
  expect(screen.getByRole("region", { name: "Tasks" })).toBeTruthy();
  await fireEvent.click(screen.getByRole("button", { name: "Table" }));
  await rerender({ nodes: nodes.slice(0, 200) });
  // What the person chose stays.
  expect(screen.queryByRole("region", { name: "Tasks" })).toBeNull();
});

it("graph: a phone opens the table, and draws the graph when asked", async () => {
  phone = true;
  try {
    render(Graph, { nodes: [{ id: "a", title: "extract" }], edges: [], label: "Tasks", nodeHead: "Task" });
    expect(screen.queryByRole("region", { name: "Tasks" })).toBeNull();
    await fireEvent.click(screen.getByRole("button", { name: "Graph" }));
    expect(screen.getByRole("region", { name: "Tasks" })).toBeTruthy();
  } finally {
    phone = false;
  }
});

it("grid: one cell in the tab order, and the arrow keys move it", async () => {
  render(RunGrid, {
    runs: runs.slice(0, 3),
    tasks: [
      { id: "x", title: "extract" },
      { id: "y", title: "clean" },
    ],
    cell: (run, task) => (task.id === "y" && run.id === "r2" ? undefined : { state: ok }),
    label: "Runs",
    taskHead: "Task",
  });
  const grid = screen.getByRole("grid");
  const inOrder = () => [...grid.querySelectorAll('[tabindex="0"]')].map((c) => c.getAttribute("aria-label"));
  expect(inOrder()).toEqual(["extract, Run 0: Succeeded"]);
  const press = async (key: string, more = {}) => fireEvent.keyDown(document.activeElement ?? grid, { key, ...more });
  grid.querySelector<HTMLElement>('[tabindex="0"]')?.focus();
  await press("ArrowDown");
  await press("End");
  expect(inOrder()).toEqual(["clean, Run 2: not in this run"]);
  await press("ArrowRight");
  await press("ArrowDown");
  expect(document.activeElement?.getAttribute("aria-label")).toBe("clean, Run 2: not in this run");
  await press("Home", { ctrlKey: true });
  await press("ArrowUp");
  expect(document.activeElement?.getAttribute("href")).toBe("/runs/0");
});

it("grid: a screen that turns narrow keeps its one cell among those a phone shows", async () => {
  const props = {
    runs,
    tasks: [{ id: "x", title: "extract" }],
    cell: () => ({ state: ok }),
    label: "Runs",
    taskHead: "Task",
  };
  const inOrder = () =>
    [...screen.getByRole("grid").querySelectorAll('[tabindex="0"]')].map((c) => c.getAttribute("data-at"));
  const lists: (EventTarget & { matches: boolean })[] = [];
  const before = window.matchMedia;
  window.matchMedia = (media) => {
    const list = Object.assign(new EventTarget(), { media, matches: false });
    lists.push(list);
    return list as unknown as MediaQueryList;
  };
  const turn = async (matches: boolean) => {
    for (const list of lists) {
      list.matches = matches;
      list.dispatchEvent(new Event("change"));
    }
    await tick();
  };
  try {
    render(RunGrid, props);
    screen.getByRole("grid").querySelector<HTMLElement>('[data-at="0:11"]')?.focus();
    await tick();
    expect(inOrder()).toEqual(["0:11"]);
    await turn(true);
    expect(inOrder()).toEqual(["1:7"]);
    await turn(false);
    expect(inOrder()).toEqual(["0:11"]);
  } finally {
    window.matchMedia = before;
  }
});

it("timeline: says each attempt in words and how long the task took, up to now while it runs", () => {
  render(Timeline, {
    rows: [
      {
        id: "x",
        title: "extract",
        state: running,
        bars: [
          { from: 0, to: 60_000, title: "Attempt 1", state: failed },
          { from: 90_000, title: "Attempt 2", state: running },
        ],
      },
      { id: "y", title: "clean", state: { word: "Pending", tone: "plain", busy: true }, bars: [] },
    ],
    label: "Timeline",
    now: 120_000,
  });
  const [x, y] = within(screen.getByRole("list", { name: "Timeline" })).getAllByRole("listitem");
  expect(x.textContent).toMatch(/Attempt 1: Failed, started after .+, took .+/);
  expect(x.textContent).toMatch(/Attempt 2: Running/);
  expect(y.textContent).toMatch(/Took\s*–/);
});

it("strip: the ten newest runs as links that say the run and its state, or a few words for none", async () => {
  const { rerender } = render(RunStrip, { runs, label: "Last runs" });
  const links = within(screen.getByRole("list", { name: "Last runs" })).getAllByRole("link");
  expect(links).toHaveLength(10);
  expect(links[1].getAttribute("aria-label")).toBe("Run 1: Failed");
  await rerender({ runs: [], label: "Last runs" });
  expect(screen.getByText("No runs yet")).toBeTruthy();
});
