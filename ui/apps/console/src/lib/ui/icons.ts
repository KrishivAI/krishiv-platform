// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// PROVENANCE: the icons.js at d32c33817 (drawn for Krishiv; 24 px grid), as element lists so no markup string is
// rendered. Temporary: replaced by @krishiv/ui (UI-A2), no later than 2026-12-06.

export type IconElement = readonly ["path" | "circle" | "rect" | "ellipse", Readonly<Record<string, string>>];

export const ICONS = {
  menu: [["path", { d: "M4 6h16M4 12h16M4 18h16" }]],
  search: [
    ["circle", { cx: "11", cy: "11", r: "7" }],
    ["path", { d: "M20 20l-3.5-3.5" }],
  ],
  plus: [["path", { d: "M12 5v14M5 12h14" }]],
  help: [
    ["circle", { cx: "12", cy: "12", r: "9" }],
    ["path", { d: "M9.5 9.5a2.5 2.5 0 1 1 3.5 2.3c-.6.3-1 .9-1 1.6v.6M12 17.2v.1" }],
  ],
  sun: [
    ["circle", { cx: "12", cy: "12", r: "4" }],
    [
      "path",
      { d: "M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" },
    ],
  ],
  moon: [["path", { d: "M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z" }]],
  monitor: [
    ["rect", { x: "3", y: "4", width: "18", height: "12", rx: "2" }],
    ["path", { d: "M8 20h8M12 16v4" }],
  ],
  cd: [["path", { d: "M6 9l6 6 6-6" }]],
  cr: [["path", { d: "M9 6l6 6-6 6" }]],
  dash: [
    ["rect", { x: "3", y: "3", width: "8", height: "10", rx: "1.5" }],
    ["rect", { x: "13", y: "3", width: "8", height: "6", rx: "1.5" }],
    ["rect", { x: "13", y: "11", width: "8", height: "10", rx: "1.5" }],
    ["rect", { x: "3", y: "15", width: "8", height: "6", rx: "1.5" }],
  ],
  table: [
    ["rect", { x: "3", y: "4", width: "18", height: "16", rx: "2" }],
    ["path", { d: "M3 10h18M9 10v10M15 10v10" }],
  ],
  layers: [
    ["path", { d: "M12 3l9 5-9 5-9-5z" }],
    ["path", { d: "M3 13l9 5 9-5" }],
  ],
  file: [
    ["path", { d: "M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9z" }],
    ["path", { d: "M14 3v6h6" }],
  ],
  home: [["path", { d: "M3 11l9-7 9 7M5 9.5V20h5v-6h4v6h5V9.5" }]],
  db: [
    ["ellipse", { cx: "12", cy: "5.5", rx: "8", ry: "3" }],
    ["path", { d: "M4 5.5v13c0 1.7 3.6 3 8 3s8-1.3 8-3v-13M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3" }],
  ],
  code: [["path", { d: "M8 8l-4 4 4 4M16 8l4 4-4 4M13.5 5l-3 14" }]],
  folder: [["path", { d: "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" }]],
  bell: [["path", { d: "M6 9a6 6 0 0 1 12 0c0 6 2.5 7.5 2.5 7.5h-17S6 15 6 9M10 20a2.2 2.2 0 0 0 4 0" }]],
  jobs: [
    ["rect", { x: "3", y: "5", width: "18", height: "16", rx: "2" }],
    ["path", { d: "M3 10h18M8 3v4M16 3v4M12 13v3l2 1.2" }],
  ],
  pipe: [
    ["rect", { x: "3", y: "3", width: "6", height: "6", rx: "1" }],
    ["rect", { x: "15", y: "15", width: "6", height: "6", rx: "1" }],
    ["path", { d: "M6 9v3a3 3 0 0 0 3 3h6" }],
  ],
  cpu: [
    ["rect", { x: "6", y: "6", width: "12", height: "12", rx: "2" }],
    ["rect", { x: "9.5", y: "9.5", width: "5", height: "5" }],
    ["path", { d: "M9 2.5v3M15 2.5v3M9 18.5v3M15 18.5v3M2.5 9h3M2.5 15h3M18.5 9h3M18.5 15h3" }],
  ],
  hist: [
    ["path", { d: "M3.5 12a8.5 8.5 0 1 0 2.6-6.1L3.5 8.5" }],
    ["path", { d: "M3.5 3.5v5h5M12 7.5V12l3 2" }],
  ],
  shield: [["path", { d: "M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6z" }]],
  audit: [
    ["path", { d: "M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9z" }],
    ["path", { d: "M14 3v6h6M8 13h8M8 17h5" }],
  ],
  usage: [["path", { d: "M5 20V11M11 20V5M17 20v-6M2.5 20.5h19" }]],
  sliders: [
    ["path", { d: "M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12M20 18h0" }],
    ["circle", { cx: "16", cy: "6", r: "2" }],
    ["circle", { cx: "10", cy: "12", r: "2" }],
    ["circle", { cx: "18", cy: "18", r: "2" }],
  ],
  key: [
    ["circle", { cx: "8", cy: "15", r: "4" }],
    ["path", { d: "M11 12l9-9M17 6l3 3M14 9l2 2" }],
  ],
  lock: [
    ["rect", { x: "5", y: "11", width: "14", height: "10", rx: "2" }],
    ["path", { d: "M8 11V7a4 4 0 0 1 8 0v4" }],
  ],
  warn: [
    ["path", { d: "M12 3.5l9.5 17h-19z" }],
    ["path", { d: "M12 10v4.5M12 17.3v.1" }],
  ],
  err: [
    ["circle", { cx: "12", cy: "12", r: "9" }],
    ["path", { d: "M12 7.5v5.5M12 16.3v.1" }],
  ],
  copy: [
    ["rect", { x: "8", y: "8", width: "13", height: "13", rx: "2" }],
    ["path", { d: "M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h3" }],
  ],
  x: [["path", { d: "M6 6l12 12M18 6L6 18" }]],
  play: [["path", { d: "M7 4.8v14.4L19.5 12z" }]],
  down: [["path", { d: "M12 4v11M7 10l5 5 5-5M5 20h14" }]],
  check: [["path", { d: "M5 12.5l4.5 4.5L19 7" }]],
  users: [
    ["circle", { cx: "9", cy: "8", r: "3.5" }],
    ["path", { d: "M2 20a7 7 0 0 1 14 0M16 4.5a3.5 3.5 0 0 1 0 7M18 13.5a7 7 0 0 1 4 6.5" }],
  ],
  user: [
    ["circle", { cx: "12", cy: "8", r: "4" }],
    ["path", { d: "M4 21a8 8 0 0 1 16 0" }],
  ],
  term: [
    ["rect", { x: "3", y: "4", width: "18", height: "16", rx: "2" }],
    ["path", { d: "M7 9l3 3-3 3M12.5 15H17" }],
  ],
  info: [
    ["circle", { cx: "12", cy: "12", r: "9" }],
    ["path", { d: "M12 11v5.5M12 7.6v.1" }],
  ],
  cmd: [["path", { d: "M9 6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3z" }]],
  refresh: [["path", { d: "M20 11a8 8 0 0 0-14.6-4.5M4 4v4h4M4 13a8 8 0 0 0 14.6 4.5M20 20v-4h-4" }]],
  book: [["path", { d: "M4 19V5a2 2 0 0 1 2-2h14v14H6a2 2 0 0 0-2 2 2 2 0 0 0 2 2h14" }]],
  // Drawn for the notebook page on the same grid: a "more" menu and a cell's "clear output".
  more: [["path", { d: "M5 12h.01M12 12h.01M19 12h.01", "stroke-width": "3" }]],
  erase: [["path", { d: "M8 20h12M5.5 14.5l8-8 5 5-6.5 6.5H9.5z" }]],
} as const satisfies Record<string, readonly IconElement[]>;

export type IconName = keyof typeof ICONS;
