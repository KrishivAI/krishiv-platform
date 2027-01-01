// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A Python error in few words: what it says, the cell's line it came from and Python's own tip. No DOM.
import { plainTraceback } from "./outputs.ts";

export interface PyError {
  title: string;
  /** The line of the cell's own text, not of a library. */
  line?: number;
  /** The name Python suggests ("Did you mean: 'groupBy'?"). */
  tip?: string;
}

/** What Python raises when a run is stopped. */
export const INTERRUPTED = "KeyboardInterrupt";

// The kernel names the cell's own text "Cell In[3]", an older one "<ipython-input-3-…>".
const OWN_LINE = /^(?=.*(?:Cell In ?\[|<ipython-input|<cell|<stdin>)).*?\bline (\d+)/m;
// A syntax error has no frame of its own: the place stands behind its text, "invalid syntax (3318.py, line 2)".
const SYNTAX_PLACE = /\s*\([^()]*\bline (\d+)\)$/;
const TIP = /Did you mean:? ['"`]?([\w.]+)['"`]?\?/;

export function pyError(e: { ename: string; evalue: string; traceback: string[] }): PyError {
  const trace = plainTraceback(e.traceback);
  const first = (e.evalue.trim().split("\n", 1)[0] ?? "").replace(/^\[[A-Z0-9_.]+\]\s*/, "");
  const place = SYNTAX_PLACE.exec(first);
  const said = first
    .replace(SYNTAX_PLACE, "")
    .replace(TIP, "")
    .replace(/[\s.]+$/, "");
  // One word alone ("'price'") says nothing without the kind of error before it.
  const title = said === "" ? e.ename : /\s/.test(said) ? said : `${e.ename}: ${said}`;
  const line = Number((place ?? OWN_LINE.exec(trace))?.[1]);
  const tip = (TIP.exec(e.evalue) ?? TIP.exec(trace))?.[1];
  return { title, ...(line > 0 ? { line } : {}), ...(tip ? { tip } : {}) };
}
