// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Notebook page: a Python cell starts the
// session's kernel through the relay with its stages shown, opens `/k/{kernel}/channels` with Jupyter's subprotocol
// and the ticket as the first frame, reads the stored outputs, asks replay, and runs the cell; a reconnect mid-cell
// shows each output once (stored first, then replay); interrupt and restart are Jupyter messages; Stop kernel goes
// through `platformd`; a gone kernel offers a new one. The bridge is a fake in the test (`routeWebSocket`).
import { expect, test, type Page, type Route, type WebSocketRoute } from "@playwright/test";
import { createHash } from "node:crypto";
import { NB_FILE, NOTEBOOK, NOTEBOOK_SESSION, NOW, relayNotebook, stubApi } from "./stubs";
import { decodeMessage, encodeMessage, type JupyterMessage } from "../src/lib/notebooks/wire";

type Json = Record<string, unknown>;
const KERNEL = { id: "krn_1", language: "python", kernel_no: 1, since: NOW };

/** A fake kernel bridge behind the relay: records what the page sends, answers what the test says. */
class Bridge {
  sockets: WebSocketRoute[] = [];
  /** Per socket: the text frames (tickets) and the Jupyter message types, in order. */
  frames: (Json | string)[][] = [];
  requests: JupyterMessage[] = [];
  replays: Json[] = [];
  /** The replay answer's content, and the messages replayed after it. */
  table: Json = { cells: [], lost: [] };
  replay: JupyterMessage[] = [];
  /** While set, a replay request gets no answer: the socket is open, and nothing may be sent yet. */
  held = false;

  attach(ws: WebSocketRoute) {
    const i = this.sockets.push(ws) - 1;
    this.frames[i] = [];
    ws.onMessage((data) => {
      if (typeof data === "string") {
        this.frames[i]?.push(JSON.parse(data) as Json);
        return;
      }
      const buf = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength) as ArrayBuffer;
      const m = decodeMessage(buf);
      if (!m) return;
      this.frames[i]?.push(m.header.msg_type);
      if (m.header.msg_type === "krishiv_replay_request") {
        this.replays.push(m.content);
        if (this.held) return;
        this.send(ws, reply("control", "krishiv_replay_reply", this.table));
        for (const r of this.replay) this.send(ws, r);
      } else this.requests.push(m);
    });
  }

  send(ws: WebSocketRoute | undefined, m: JupyterMessage) {
    ws?.send(Buffer.from(encodeMessage(m)));
  }

  get last() {
    return this.sockets.at(-1);
  }

  /** Runs the page's latest `execute_request` as execution `exec` (exec_no `n`), sending `lines` as stdout. */
  output(req: JupyterMessage, seq: number, text: string, n = 1) {
    return iopub(req, "stream", { name: "stdout", text }, { seq, exec_no: n });
  }
}

let msgNo = 0;
function reply(channel: JupyterMessage["channel"], msg_type: string, content: Json, parent?: JupyterMessage) {
  return {
    channel,
    header: { msg_id: `k-${++msgNo}`, msg_type, session: "kernel", username: "", date: NOW, version: "5.3" },
    parent_header: parent?.header ?? {},
    metadata: {},
    content,
  } satisfies JupyterMessage;
}
function iopub(
  req: JupyterMessage,
  msg_type: string,
  content: Json,
  k: { seq: number; exec_no?: number; stored?: boolean },
) {
  const m = reply("iopub", msg_type, content, req);
  m.metadata = {
    krishiv: {
      execution: req.header.msg_id,
      kernel_no: 1,
      exec_no: k.exec_no ?? 1,
      cell_id: (req.metadata as { cellId?: string }).cellId,
      seq: k.seq,
      stored: k.stored ?? true,
    },
  };
  return m;
}

type Setup = {
  bridge: Bridge;
  tickets: Json[];
  starts: { auth: string | undefined; cookie: string | undefined; body: Json }[];
  stops: string[];
  outputs: { cells: Json[] };
  /** Clear outputs calls: the cell asked (none for all) and the ticket sent. */
  clears: { cell: string | null; auth: string | undefined }[];
  /** What a clear answers: the status and, for all cells, the body. */
  clearAnswer: { status: number; json?: Json };
  downloads: { query: string; auth: string | undefined }[];
  /** What the session read answers for the kernel. */
  kernel: Json;
};

/** `before` sets up routes (or the stored outputs) the page reads at its open. */
async function open(
  page: Page,
  kernel: Json = { ...KERNEL, state: "ready" },
  before?: (s: Setup) => Promise<void>,
): Promise<Setup> {
  const s: Setup = {
    bridge: new Bridge(),
    tickets: [],
    starts: [],
    stops: [],
    outputs: { cells: [] },
    clears: [],
    clearAnswer: { status: 200, json: { refused_cells: [] } },
    downloads: [],
    kernel,
  };
  const stubs = await stubApi(page);
  let n = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-tickets",
    async (route: Route) => {
      const b = JSON.parse(route.request().postData() ?? "{}") as Json;
      s.tickets.push(b);
      return route.fulfill({
        json: { ticket: `nbt-${++n}`, right: b.right, expires_at: "2026-12-13T18:00:00Z" },
      });
    },
  );
  await page.route(
    (url) => url.pathname === `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions/${NOTEBOOK_SESSION.id}`,
    (route: Route) => route.fulfill({ json: { ...NOTEBOOK_SESSION, kernels: [s.kernel] } }),
  );
  await page.route(
    (url) =>
      url.pathname ===
      `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions/${NOTEBOOK_SESSION.id}/kernels/${KERNEL.id}:stop`,
    (route: Route) => {
      s.stops.push(route.request().method());
      return route.fulfill({ status: 204 });
    },
  );
  await page.route(
    (url) => url.pathname === `/k/sessions/${NOTEBOOK_SESSION.id}/kernels`,
    async (route: Route) => {
      const h = await route.request().allHeaders();
      s.starts.push({
        auth: h["authorization"],
        cookie: h["cookie"],
        body: JSON.parse(route.request().postData() ?? "{}") as Json,
      });
      return route.fulfill({ json: { ...KERNEL, state: "starting", stage: "sandbox" } });
    },
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}/outputs`,
    async (route: Route) => {
      if (route.request().method() === "PUT") return route.fulfill({ json: { object_version: "o1" } });
      if (route.request().method() !== "DELETE") return route.fulfill({ json: s.outputs });
      const h = await route.request().allHeaders();
      s.clears.push({ cell: new URL(route.request().url()).searchParams.get("cell"), auth: h["authorization"] });
      const a = s.clearAnswer;
      return a.status >= 400
        ? route.fulfill({ status: a.status, json: { error: { code: a.json?.code, message: "refused" } } })
        : route.fulfill({ status: a.status, json: a.json ?? {} });
    },
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}:download`,
    async (route: Route) => {
      const h = await route.request().allHeaders();
      s.downloads.push({ query: new URL(route.request().url()).search, auth: h["authorization"] });
      return route.fulfill({ contentType: "application/x-ipynb+json", body: '{"cells":[]}' });
    },
  );
  await page.routeWebSocket(
    (url) => url.pathname === `/k/${KERNEL.id}/channels`,
    (ws) => s.bridge.attach(ws),
  );
  await before?.(s);
  await page.goto(`/w/acme/notebooks/${NB_FILE}`);
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toBeVisible();
  return s;
}

const GROUPBY_ERROR = {
  output_type: "error",
  ename: "AttributeError",
  evalue: "'DataFrame' object has no attribute 'groupby'. Did you mean: 'groupBy'?",
  traceback: [
    "Traceback (most recent call last):",
    'Cell In[1], line 2\n      1 df = spark.table("iot.readings")\n----> 2 df.groupby("device_id").count()',
    "AttributeError: 'DataFrame' object has no attribute 'groupby'. Did you mean: 'groupBy'?",
  ],
};

const cell = (page: Page, n: number) =>
  page
    .getByRole("list", { name: "Cells" })
    .getByRole("listitem")
    .nth(n - 1);
/** Opens the "…" menu of the page or of a cell, and gives the menu's item. */
async function menuItem(page: Page, name: string, of = "late devices") {
  await page.getByRole("button", { name: `More actions: ${of}` }).click();
  return page.getByRole("menuitem", { name, exact: true });
}
const runPython = (page: Page) => cell(page, 3).getByRole("button", { name: "Run this cell" }).click();

async function executed(s: Setup): Promise<JupyterMessage> {
  await expect.poll(() => s.bridge.requests.filter((r) => r.header.msg_type === "execute_request").length).toBe(1);
  return s.bridge.requests.find((r) => r.header.msg_type === "execute_request") as JupyterMessage;
}

test("a Python cell starts the kernel with its stages, sends the ticket first and runs", async ({ page }) => {
  const s = await open(page);
  await runPython(page);
  await expect(page.getByRole("group", { name: "Python starts" })).toBeVisible();
  await expect(page.getByRole("group", { name: "Python starts" })).toHaveCount(0);

  expect(s.starts).toEqual([{ auth: "Bearer nbt-2", cookie: undefined, body: { language: "python" } }]);
  // The stages go before the socket asks for its ticket; the execute request comes only after it.
  const req = await executed(s);
  expect(s.tickets.slice(1, 3)).toEqual([
    { file_id: NB_FILE, right: "run" },
    { file_id: NB_FILE, right: "run", kernel_id: KERNEL.id },
  ]);
  expect(s.bridge.sockets).toHaveLength(1);
  expect(s.bridge.frames[0]?.slice(0, 2)).toEqual([{ ticket: "nbt-3" }, "krishiv_replay_request"]);
  expect(new URL(s.bridge.last?.url() ?? "").search).toBe("");
  expect(s.bridge.replays[0]).toEqual({ executions: [] });
  expect(req.metadata).toEqual({ cellId: "py1" });
  expect(req.content).toMatchObject({ code: "df = spark.table('t')", allow_stdin: false });

  const b = s.bridge;
  b.send(b.last, reply("iopub", "status", { execution_state: "busy" }, req));
  b.send(b.last, iopub(req, "execute_input", { execution_count: 4, code: "" }, { seq: 0 }));
  await expect(cell(page, 3).getByText(/^Python, running/)).toBeVisible();
  b.send(b.last, b.output(req, 1, "214\n"));
  b.send(b.last, reply("shell", "execute_reply", { status: "ok", execution_count: 4 }, req));
  b.send(b.last, reply("iopub", "status", { execution_state: "idle" }, req));
  const out = page.getByRole("region", { name: "Result of cell 3" });
  await expect(out.locator("pre")).toHaveText("214\n");
  await expect(cell(page, 3).getByText(/^Python, [\d.]+ m?s$/)).toBeVisible();
});

test("rich outputs show as a table, an image and Markdown; HTML and links never run", async ({ page }) => {
  const s = await open(page);
  await runPython(page);
  const req = await executed(s);
  const b = s.bridge;
  const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
  const rows = Array.from({ length: 1001 }, (_, i) => ({ n: i, s: i === 0 ? null : `r${i}` }));
  const shown = [
    {
      data: {
        "application/vnd.dataresource+json": { schema: { fields: [{ name: "n" }, { name: "s" }] }, data: rows },
        "text/plain": "DataFrame[n: int, s: string]",
      },
      metadata: { krishiv: { total_rows: 25_000 } },
    },
    { data: { "image/png": png, "text/plain": "<Figure 1>" }, metadata: { "image/png": { width: 32, height: 24 } } },
    {
      data: {
        "text/markdown": "## Totals\n\n- **25** rows\n- [docs](https://docs.example/x) [bad](javascript:alert(1))",
      },
    },
    { data: { "text/html": "<img src=x onerror=alert(1)>" } },
  ];
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1, code: "" }, { seq: 0 }));
  shown.forEach((c, i) =>
    b.send(b.last, iopub(req, "display_data", { ...c, metadata: c.metadata ?? {} }, { seq: i + 1 })),
  );
  b.send(b.last, reply("shell", "execute_reply", { status: "ok", execution_count: 1 }, req));

  const out = page.getByRole("region", { name: "Result of cell 3" });
  const grid = out.getByRole("table");
  await expect(grid.getByRole("columnheader")).toHaveText(["n", "s"]);
  await expect(grid.locator("tbody tr")).toHaveCount(1000);
  await expect(grid.locator("tbody tr").first().locator("td")).toHaveText(["0", "NULL"]);
  await expect(out.getByText("Showing 1,000 of 25,000 rows")).toBeVisible();
  const img = out.getByRole("img", { name: "<Figure 1>" });
  await expect(img).toHaveAttribute("src", `data:image/png;base64,${png}`);
  await expect(img).toHaveAttribute("width", "32");
  await expect(out.getByRole("heading", { name: "Totals" })).toBeVisible();
  await expect(out.locator(".nb-md strong")).toHaveText("25");
  await expect(out.getByRole("link", { name: "docs" })).toHaveAttribute("href", "https://docs.example/x");
  await expect(out.getByRole("link", { name: "bad" })).toHaveCount(0);
  await expect(out.getByText("This output uses HTML or JavaScript")).toBeVisible();
  await expect(out.locator("img")).toHaveCount(1);
});

test("a reconnect mid-cell reads the stored outputs first and shows each message once", async ({ page }) => {
  const s = await open(page);
  await runPython(page);
  const req = await executed(s);
  const b = s.bridge;
  const out = page.getByRole("region", { name: "Result of cell 3" });
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1 }, { seq: 0 }));
  b.send(b.last, b.output(req, 1, "a\n"));
  await expect(out.locator("pre")).toHaveText("a\n");

  // The relay copy goes away; the store holds 1 and 2, the bridge replays 2 again and then 3.
  s.outputs = {
    cells: [
      {
        cell_id: "py1",
        kernel: KERNEL.id,
        kernel_no: 1,
        execution: req.header.msg_id,
        exec_no: 1,
        seq: 2,
        object_version: "o1",
        outputs: [{ output_type: "stream", name: "stdout", text: "a\nb\n" }],
      },
    ],
  };
  b.table = {
    cells: [{ cell_id: "py1", execution: req.header.msg_id, kernel_no: 1, exec_no: 1, acked_seq: 2 }],
    lost: [],
  };
  b.replay = [b.output(req, 2, "b\n"), b.output(req, 3, "c\n")];
  await b.last?.close({ code: 4000, reason: "" });
  await expect(page.getByText("The connection to Python was lost. Connecting again…")).toBeVisible();
  await expect.poll(() => b.sockets.length, { timeout: 5_000 }).toBe(2);
  await expect(out.locator("pre")).toHaveText("a\nb\nc\n");
  expect(b.replays[1]).toEqual({ executions: [{ cell_id: "py1", execution: req.header.msg_id, seq: 2 }] });
  expect(b.frames[1]?.[0]).toEqual({ ticket: expect.stringMatching(/^nbt-/) as unknown as string });

  // A live message the page already has is dropped; the next one follows.
  b.send(b.last, b.output(req, 3, "c\n"));
  b.send(b.last, b.output(req, 4, "d\n"));
  await expect(out.locator("pre")).toHaveText("a\nb\nc\nd\n");
});

test("a cell that ends while the socket is down: Run all stops there and can be pressed again", async ({ page }) => {
  const s = await open(page);
  const b = s.bridge;
  // The SQL cell above succeeds at once.
  await page.route(
    (url) => /\/statements(\/[^/]+(\/result)?)?$/.test(url.pathname),
    (route: Route) =>
      route.fulfill({
        json: new URL(route.request().url()).pathname.endsWith("/result")
          ? { columns: [], rows: [] }
          : { id: "run-0", state: "succeeded", compute: "default", submitted_at: NOW, elapsed_ms: 1, row_count: 0 },
      }),
  );
  const all = page.getByRole("button", { name: "Run all" });
  await all.click();
  const req = await executed(s);
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1 }, { seq: 0 }));
  await expect(cell(page, 3)).toContainText("Python, running");
  await expect(all).toHaveCount(0);

  // The reply is sent to nobody. The kernel's answer to what it is asked next says that the cell has ended.
  await b.last?.close({ code: 4000, reason: "" });
  await expect.poll(() => b.sockets.length, { timeout: 5_000 }).toBe(2);
  await expect.poll(() => b.requests.map((r) => r.header.msg_type)).toContain("kernel_info_request");
  await expect(cell(page, 3)).toContainText("Python, running");
  const info = b.requests.find((r) => r.header.msg_type === "kernel_info_request") as JupyterMessage;
  b.send(b.last, reply("shell", "kernel_info_reply", { status: "ok" }, info));
  await expect(cell(page, 3)).toContainText("Python, ended");
  await expect(cell(page, 3)).toContainText("Ended while the connection was lost");
  await expect(all).toBeEnabled();
});

test("a cell another page load started, ending while the socket is down, ends here too; a newer run goes on", async ({
  page,
}) => {
  const request = (cellId: string) => {
    const m = reply("shell", "execute_request", {});
    m.metadata = { cellId };
    return m;
  };
  const ran = request("py1");
  const s = await open(page, undefined, async (s) => {
    await page.route(
      (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions",
      (route: Route) => route.fulfill({ json: { ...NOTEBOOK_SESSION, kernels: [{ ...KERNEL, state: "ready" }] } }),
    );
    s.bridge.replay = [iopub(ran, "execute_input", { execution_count: 4 }, { seq: 0 })];
  });
  const b = s.bridge;
  const infos = () => b.requests.filter((r) => r.header.msg_type === "kernel_info_request");
  await expect(cell(page, 3)).toContainText("Python, running");
  expect(infos()).toHaveLength(0);

  // It ends while the socket is down; the kernel's answer to the question says so.
  await b.last?.close({ code: 4000, reason: "" });
  await expect.poll(() => infos().length, { timeout: 5_000 }).toBe(1);
  await expect(cell(page, 3)).toContainText("Python, running");
  b.send(b.last, reply("shell", "kernel_info_reply", { status: "ok" }, infos()[0]));
  await expect(cell(page, 3)).toContainText("Python, ended");
  await expect(cell(page, 3)).toContainText("Ended while the connection was lost");

  // The next time, a newer run of the cell starts between the question and its answer: that one goes on.
  const second = request("py1");
  b.replay = [];
  b.send(b.last, iopub(second, "execute_input", { execution_count: 5 }, { seq: 0, exec_no: 2 }));
  await expect(cell(page, 3)).toContainText("Python, running");
  await b.last?.close({ code: 4000, reason: "" });
  await expect.poll(() => infos().length, { timeout: 5_000 }).toBe(2);
  const third = request("py1");
  b.send(b.last, iopub(third, "execute_input", { execution_count: 6 }, { seq: 0, exec_no: 3 }));
  b.send(b.last, iopub(third, "stream", { name: "stdout", text: "new\n" }, { seq: 1, exec_no: 3 }));
  b.send(b.last, reply("shell", "kernel_info_reply", { status: "ok" }, infos()[1]));
  b.send(b.last, iopub(third, "stream", { name: "stdout", text: "more\n" }, { seq: 2, exec_no: 3 }));
  await expect(page.getByRole("region", { name: "Result of cell 3" }).locator("pre")).toHaveText("new\nmore\n");
  await expect(cell(page, 3)).toContainText("Python, running");
});

test("a kernel that restarts at the open is waited for, then attached to", async ({ page }) => {
  const restarting = { ...KERNEL, state: "restarting" };
  const s = await open(page, restarting, async () => {
    await page.route(
      (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions",
      (route: Route) => route.fulfill({ json: { ...NOTEBOOK_SESSION, kernels: [restarting] } }),
    );
  });
  expect(s.bridge.sockets).toHaveLength(0);
  s.kernel = { ...KERNEL, state: "ready" };
  await expect.poll(() => s.bridge.sockets.length, { timeout: 5_000 }).toBe(1);
  await expect(await menuItem(page, "Restart Python")).toBeEnabled();
});

test("interrupt and restart are Jupyter messages; Stop kernel goes through the API", async ({ page }) => {
  const s = await open(page);
  await runPython(page);
  const req = await executed(s);
  const b = s.bridge;
  b.send(b.last, reply("iopub", "status", { execution_state: "busy" }, req));
  await page.getByRole("button", { name: "Stop", exact: true }).click();
  await expect.poll(() => b.requests.map((r) => r.header.msg_type)).toContain("interrupt_request");
  b.send(b.last, reply("iopub", "status", { execution_state: "idle" }, req));

  await (await menuItem(page, "Restart Python")).click();
  await expect.poll(() => b.requests.at(-1)?.content).toEqual({ restart: true });
  expect(b.requests.at(-1)?.channel).toBe("control");
  await expect(page.getByText("Python is starting again.")).toBeVisible();
  b.send(b.last, reply("control", "shutdown_reply", { status: "ok", restart: true }, b.requests.at(-1)));
  await expect(page.getByText("Python is starting again.")).toHaveCount(0);

  await (await menuItem(page, "Stop Python")).click();
  await expect(page.getByText("Python was stopped. Its results and the file are kept.")).toBeVisible();
  expect(s.stops).toEqual(["POST"]);
  await expect(page.getByRole("button", { name: "Start Python" })).toBeVisible();
});

test("Stop before the connection is there: the run is not sent, and the next one is", async ({ page }) => {
  const s = await open(page, { ...KERNEL, state: "ready" }, async (x) => void (x.bridge.held = true));
  const b = s.bridge;
  await runPython(page);
  await expect.poll(() => b.replays.length).toBe(1);
  await expect(cell(page, 3).getByText("Python, waiting")).toBeVisible();
  await page.getByRole("button", { name: "Stop", exact: true }).click();
  await expect(cell(page, 3).getByText("Python", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Run all" })).toBeVisible();

  b.held = false;
  b.send(b.last, reply("control", "krishiv_replay_reply", b.table));
  await runPython(page);
  // One run only: the second.
  const req = await executed(s);
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1 }, { seq: 0 }));
  await expect(cell(page, 3).getByText(/^Python, running/)).toBeVisible();
  expect(b.requests.filter((r) => r.header.msg_type === "execute_request")).toHaveLength(1);
  expect(b.requests.map((r) => r.header.msg_type)).not.toContain("interrupt_request");
});

test("Stop while the connection is away: the page says so, and the cell is stopped once it is back", async ({
  page,
}) => {
  const s = await open(page);
  const b = s.bridge;
  await runPython(page);
  const req = await executed(s);
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1 }, { seq: 0 }));
  await expect(cell(page, 3).getByText(/^Python, running/)).toBeVisible();
  b.held = true;
  await b.last?.close({ code: 4000, reason: "" });
  await expect(page.getByText("The connection to Python was lost. Connecting again…")).toBeVisible();
  const stop = page.getByRole("button", { name: "Stop", exact: true });
  await stop.click();
  const later = page.getByText("Python is not connected. The cell is stopped as soon as the connection is back.");
  await expect(later).toBeVisible();
  await stop.click();

  await expect.poll(() => b.replays.length, { timeout: 5_000 }).toBe(2);
  b.send(b.last, reply("control", "krishiv_replay_reply", b.table));
  await expect(later).toHaveCount(0);
  await expect.poll(() => b.requests.filter((r) => r.header.msg_type === "interrupt_request").length).toBe(1);
  expect(b.requests.filter((r) => r.header.msg_type === "execute_request")).toHaveLength(1);
});

test("Stop while the connection is away: a second run of the running cell is not sent, and the first is stopped", async ({
  page,
}) => {
  const s = await open(page);
  const b = s.bridge;
  await runPython(page);
  const req = await executed(s);
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1 }, { seq: 0 }));
  await expect(cell(page, 3).getByText(/^Python, running/)).toBeVisible();
  b.held = true;
  await b.last?.close({ code: 4000, reason: "" });
  await expect(page.getByText("The connection to Python was lost. Connecting again…")).toBeVisible();
  await cell(page, 3).getByRole("textbox").click();
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(cell(page, 3).getByText(/^Python, running/)).toHaveCount(0);
  await page.getByRole("button", { name: "Stop", exact: true }).click();
  const later = page.getByText("Python is not connected. The cell is stopped as soon as the connection is back.");
  await expect(later).toBeVisible();
  await expect(cell(page, 3).getByText(/^Python, running/)).toBeVisible();

  await expect.poll(() => b.replays.length, { timeout: 5_000 }).toBe(2);
  b.send(b.last, reply("control", "krishiv_replay_reply", b.table));
  await expect.poll(() => b.requests.filter((r) => r.header.msg_type === "interrupt_request").length).toBe(1);
  expect(b.requests.filter((r) => r.header.msg_type === "execute_request")).toHaveLength(1);
});

test("on a phone a notebook opens at its failed Python cell, with the line and the name meant", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 500 });
  await open(page, { ...KERNEL, state: "ready" }, async (s) => {
    s.outputs = {
      cells: [
        {
          cell_id: "py1",
          kernel: KERNEL.id,
          kernel_no: 1,
          execution: "ex-1",
          exec_no: 1,
          seq: 1,
          object_version: "o1",
          outputs: [GROUPBY_ERROR],
        },
      ],
    };
  });
  await expect(cell(page, 3)).toContainText("Python, failed");
  await expect(cell(page, 3)).toContainText("Line 2. Did you mean groupBy?");
  await expect(cell(page, 3)).toHaveAttribute("aria-current", "true");
  await expect(cell(page, 3).getByRole("group", { name: /groupby/ })).toBeInViewport();
});

test("a gone kernel keeps the outputs and offers a new one", async ({ page }) => {
  const s = await open(page);
  await runPython(page);
  const req = await executed(s);
  const b = s.bridge;
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1 }, { seq: 0 }));
  b.send(b.last, b.output(req, 1, "kept\n"));
  const out = page.getByRole("region", { name: "Result of cell 3" });
  await expect(out.locator("pre")).toHaveText("kept\n");
  s.kernel = { ...KERNEL, state: "stopped", reason: "crash", outputs_lost: true };
  await b.last?.close({ code: 4000, reason: "KRISHIV_KERNEL_GONE" });
  await expect(
    page.getByText("Python stopped unexpectedly. Its results and the file are kept. Some output was not stored"),
  ).toBeVisible();
  await expect(out.locator("pre")).toHaveText("kept\n");
  await expect(page.getByRole("button", { name: "Restart Python" })).toBeVisible();
  await page.waitForTimeout(1_500);
  expect(b.sockets).toHaveLength(1);
});

test("Clear outputs clears a cell or all; a running cell keeps its output; Download sends my outputs", async ({
  page,
}) => {
  const s = await open(page);
  await runPython(page);
  const req = await executed(s);
  const b = s.bridge;
  b.send(b.last, iopub(req, "execute_input", { execution_count: 1 }, { seq: 0 }));
  b.send(b.last, b.output(req, 1, "out\n"));
  b.send(b.last, reply("shell", "execute_reply", { status: "ok", execution_count: 1 }, req));
  const out = page.getByRole("region", { name: "Result of cell 3" });
  await expect(out.locator("pre")).toHaveText("out\n");

  // One cell the relay refuses while it runs: the output stays and the page says why.
  s.clearAnswer = { status: 409, json: { code: "KRISHIV_NOTEBOOK_CELL_RUNNING" } };
  await (await menuItem(page, "Clear this cell's output", "cell 3")).click();
  await expect(page.getByText("This cell is still running. Clear its output when it finishes.")).toBeVisible();
  await expect(out.locator("pre")).toHaveText("out\n");

  // All cells, with py1 named as still running: kept, and counted.
  s.clearAnswer = { status: 200, json: { refused_cells: ["py1"] } };
  await (await menuItem(page, "Clear outputs")).click();
  await expect(page.getByText("1 cell is still running and kept its output.")).toBeVisible();
  await expect(out.locator("pre")).toHaveText("out\n");

  // Then cleared.
  s.clearAnswer = { status: 200 };
  await (await menuItem(page, "Clear this cell's output", "cell 3")).click();
  await expect(out.locator("pre")).toHaveCount(0);
  await expect(await menuItem(page, "Clear this cell's output", "cell 3")).toHaveCount(0);
  await page.keyboard.press("Escape");
  expect(s.clears.map((c) => c.cell)).toEqual(["py1", null, "py1"]);
  for (const c of s.clears) expect(c.auth).toMatch(/^Bearer nbt-/);

  // Download: the relay's file with the caller's outputs, saved under the notebook's name.
  const saved = page.waitForEvent("download");
  await (await menuItem(page, "Download with my outputs")).click();
  expect((await saved).suggestedFilename()).toBe("late devices.ipynb");
  expect(s.downloads).toEqual([
    { query: "?outputs=mine", auth: expect.stringMatching(/^Bearer nbt-/) as unknown as string },
  ]);
});

test("opening shows my stored outputs, too large or from an earlier version; the file's own behind its banner", async ({
  page,
}) => {
  const sha = (t: string) => createHash("sha256").update(t, "utf8").digest("hex");
  const py2 = { cell_type: "code", id: "py2", metadata: {}, source: "big()", outputs: [], execution_count: null };
  const stored = (cell_id: string, extra: Json) => ({
    cell_id,
    kernel: KERNEL.id,
    kernel_no: 1,
    execution: `ex-${cell_id}`,
    exec_no: 1,
    seq: 2,
    object_version: `o-${cell_id}`,
    ...extra,
  });
  const embedded: string[] = [];
  await open(page, { ...KERNEL, state: "ready" }, async (s) => {
    s.outputs = {
      cells: [
        // py1 ran `df = 1` before someone changed it: greyed.
        stored("py1", {
          source_hash: sha("df = 1"),
          outputs: [{ output_type: "stream", name: "stdout", text: "old\n" }],
        }),
        // py2 ran its code as it is now, past the cap: nothing kept.
        stored("py2", { source_hash: sha("big()"), too_large: true, outputs: [] }),
      ],
    };
    // The file carries outputs of its own (an upload): served without them, and with them on "Show them".
    await page.route(
      (url) => url.pathname === `/k/notebooks/${NB_FILE}`,
      (route: Route) => {
        const url = new URL(route.request().url());
        if (route.request().method() !== "GET") return route.fulfill({ json: { version_token: "v2" } });
        const withOutputs = url.searchParams.get("embedded_outputs") === "true";
        if (withOutputs) embedded.push(url.search);
        const cells = [...NOTEBOOK.cells, py2].map((c) =>
          withOutputs && c.id === "q1"
            ? { ...c, outputs: [{ output_type: "execute_result", data: { "text/plain": "7 devices" }, metadata: {} }] }
            : c,
        );
        return route.fulfill({
          json: { ...relayNotebook(), stored_outputs: true, notebook: { ...NOTEBOOK, cells } },
        });
      },
    );
  });

  const py1 = page.getByRole("region", { name: "Result of cell 3" });
  await expect(py1.locator("pre")).toHaveText("old\n");
  await expect(py1.getByText("Results from an earlier version of this cell")).toBeVisible();
  const py2Out = page.getByRole("region", { name: "Result of cell 4" });
  await expect(py2Out.getByText("Output too large to keep; run again to see it.")).toBeVisible();
  await expect(py2Out.getByText("Results from an earlier version of this cell")).toHaveCount(0);

  // The file's own outputs: only on "Show them", with the warning, under their cell.
  await expect(page.getByText("This file has stored outputs.")).toBeVisible();
  await expect(page.getByText(/saved into the file by whoever wrote it/)).toBeVisible();
  await expect(page.getByRole("region", { name: "Stored in the file" })).toHaveCount(0);
  await page.getByRole("button", { name: "Show them" }).click();
  const fromFile = cell(page, 2).getByRole("region", { name: "Stored in the file" });
  await expect(fromFile.locator("pre")).toHaveText("7 devices");
  expect(embedded).toEqual(["?embedded_outputs=true"]);
  await page.getByRole("button", { name: "Hide them" }).click();
  await expect(page.getByRole("region", { name: "Stored in the file" })).toHaveCount(0);
});

test("Stop kernel ends the cells that ran or waited; a refused stop says so", async ({ page }) => {
  const s = await open(page);
  await runPython(page);
  const req = await executed(s);
  const b = s.bridge;
  b.send(b.last, iopub(req, "execute_input", { execution_count: 4 }, { seq: 0 }));
  await expect(cell(page, 3).getByText(/^Python, running/)).toBeVisible();

  let refuse = true;
  await page.route(
    (url) => url.pathname.endsWith(":stop"),
    (route: Route) => (refuse ? route.fulfill({ status: 503, json: {} }) : route.fallback()),
  );
  await (await menuItem(page, "Stop Python")).click();
  await expect(page.getByText("Python could not be stopped.")).toBeVisible();
  await expect(cell(page, 3).getByText(/^Python, running/)).toBeVisible();

  refuse = false;
  await (await menuItem(page, "Stop Python")).click();
  await expect(page.getByText("Python was stopped. Its results and the file are kept.")).toBeVisible();
  await expect(page.getByText("Python could not be stopped.")).toHaveCount(0);
  await expect(cell(page, 3).getByText(/^Python, running/)).toHaveCount(0);
  await expect(cell(page, 3).getByRole("button", { name: "Run this cell" })).toBeEnabled();
});

test("a notebook whose kernel runs is attached to at its open: its output goes on and it can be interrupted", async ({
  page,
}) => {
  const ran = reply("shell", "execute_request", {});
  ran.metadata = { cellId: "py1" };
  const s = await open(page, undefined, async (s) => {
    await page.route(
      (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions",
      (route: Route) => route.fulfill({ json: { ...NOTEBOOK_SESSION, kernels: [{ ...KERNEL, state: "ready" }] } }),
    );
    const at = { cell_id: "py1", execution: ran.header.msg_id, kernel_no: 1, exec_no: 1 };
    s.outputs = {
      cells: [
        {
          ...at,
          kernel: KERNEL.id,
          seq: 1,
          object_version: "o1",
          outputs: [{ output_type: "stream", name: "stdout", text: "before\n" }],
        },
      ],
    };
    s.bridge.table = { cells: [{ ...at, acked_seq: 1 }], lost: [] };
    s.bridge.replay = [s.bridge.output(ran, 2, "after\n")];
  });
  await expect(page.getByRole("region", { name: "Result of cell 3" }).locator("pre")).toHaveText("before\nafter\n");
  expect(s.bridge.replays).toEqual([{ executions: [{ cell_id: "py1", execution: ran.header.msg_id, seq: 1 }] }]);
  expect(s.starts).toEqual([]);
  await (await menuItem(page, "Stop the running Python cell")).click();
  await expect.poll(() => s.bridge.requests.map((r) => r.header.msg_type)).toEqual(["interrupt_request"]);
  await expect(await menuItem(page, "Restart Python")).toBeEnabled();
});

test("Reload keeps the running kernel: the page attaches to it again", async ({ page }) => {
  const s = await open(page);
  await runPython(page);
  await executed(s);
  expect(s.bridge.sockets).toHaveLength(1);
  // Someone else saved: the next save is refused, and the page offers Reload.
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}`,
    (route: Route) =>
      route.request().method() === "PUT"
        ? route.fulfill({ status: 409, json: { error: { code: "KRISHIV_NOTEBOOK_CHANGED", message: "changed" } } })
        : route.fallback(),
  );
  await cell(page, 1).locator(".nb-t").dblclick();
  await page.keyboard.insertText("x");
  await page.getByRole("button", { name: "Reload" }).click({ timeout: 10_000 });
  await expect.poll(() => s.bridge.sockets.length).toBe(2);
  await expect(await menuItem(page, "Restart Python")).toBeEnabled();
  expect(s.starts).toHaveLength(1);
});
