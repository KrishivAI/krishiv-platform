// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  afterChoices,
  check,
  definitionOf,
  emptyJobForm,
  emptyTask,
  problemsUnder,
  removeTask,
  serverProblems,
  unclaimed,
  settleKeys,
  type JobFormValues,
} from "./form";
import { jobForm, patchOf } from "./saved.ts";
import type { Job } from "./model";

const JOB: Job = {
  id: "job_1",
  name: "daily_device_stats",
  current_version: 3,
  version: 7,
  paused: false,
  owner: { kind: "person", id: "usr_1" },
  run_as: { kind: "person", id: "usr_1" },
  managed_by: "console",
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-01T00:00:00Z",
  definition: {
    tasks: [
      { key: "extract", kind: "sql", statements: ["SELECT 1", "SELECT 2"] },
      {
        key: "aggregate",
        kind: "python",
        file: "jobs/aggregate.py",
        after: ["extract"],
        retries: 1,
        timeout_seconds: 3600,
      },
    ],
    triggers: [{ kind: "cron", expression: "0 2 * * *", time_zone: "Asia/Kolkata", overlap: "skip" }],
    parameters: { "run.date": "yesterday" },
  },
};

const form = (edit: (v: JobFormValues) => void = () => {}): JobFormValues => {
  const v = jobForm(JOB);
  edit(v);
  return v;
};

describe("jobForm and definitionOf", () => {
  it("read a job's definition and send it back the same, with the server's defaults spelled out", () => {
    expect(definitionOf(jobForm(JOB))).toEqual({
      tasks: [
        {
          key: "extract",
          kind: "sql",
          statements: ["SELECT 1", "SELECT 2"],
          after: [],
          retries: 0,
          retry_backoff_seconds: 30,
          timeout_seconds: null,
        },
        {
          key: "aggregate",
          kind: "python",
          file: "jobs/aggregate.py",
          after: ["extract"],
          retries: 1,
          retry_backoff_seconds: 30,
          timeout_seconds: 3600,
        },
      ],
      triggers: [{ kind: "cron", expression: "0 2 * * *", time_zone: "Asia/Kolkata", overlap: "skip" }],
      parameters: { "run.date": "yesterday" },
      timeout_seconds: null,
      compute: "auto",
    });
  });
  it("show a time limit in minutes and send it in seconds", () => {
    expect(jobForm(JOB).tasks[1]?.timeoutMin).toBe("60");
    expect(definitionOf(form((v) => (v.timeoutMin = "1.5"))).timeout_seconds).toBe(90);
  });
  it("leave out a SQL task's empty statement boxes", () => {
    const v = form((v) => v.tasks[0]?.statements.push("  "));
    expect(definitionOf(v).tasks[0]?.statements).toEqual(["SELECT 1", "SELECT 2"]);
  });
  it("start a new job with one SQL task, no schedule and the automatic compute", () => {
    expect(emptyJobForm()).toMatchObject({ tasks: [{ key: "main", kind: "sql" }], triggers: [], compute: "auto" });
  });
});

describe("check", () => {
  it("finds nothing in a saved job", () => {
    expect(check(jobForm(JOB))).toEqual({});
  });
  it("puts each problem at the server's pointer", () => {
    const p = check(
      form((v) => {
        v.name = " ";
        v.tasks[0]!.key = "Extract";
        v.tasks[0]!.retries = "11";
        v.tasks[1]!.file = "";
        v.tasks[1]!.timeoutMin = "0";
      }),
    );
    expect(Object.keys(p).sort()).toEqual([
      "/definition/tasks/0/key",
      "/definition/tasks/0/retries",
      "/definition/tasks/1/after/0",
      "/definition/tasks/1/file",
      "/definition/tasks/1/timeout_seconds",
      "/name",
    ]);
  });
  it("names a key used twice at the later task, and a task that follows itself", () => {
    const p = check(
      form((v) => {
        v.tasks[1]!.key = "extract";
        v.tasks[1]!.after = ["extract"];
      }),
    );
    expect(Object.keys(p)).toEqual(["/definition/tasks/1/key", "/definition/tasks/1/after/0"]);
  });
  it("stops at more than 10 schedules and at a compute the server cannot read", () => {
    const p = check(
      form((v) => {
        for (let i = 0; i < 10; i++) v.triggers.push({ ...v.triggers[0]! });
        v.compute = "shared:";
      }),
    );
    expect(Object.keys(p)).toEqual(["/definition/triggers", "/definition/compute"]);
    for (const compute of ["", "auto", " shared:etl ", "job:small"])
      expect(check(form((v) => (v.compute = compute)))).toEqual({});
  });
  it("finds a cycle only once the rest is valid", () => {
    const loop = form((v) => (v.tasks[0]!.after = ["aggregate"]));
    expect(Object.keys(check(loop))).toEqual(["/definition/tasks/0/after"]);
    loop.name = "";
    expect(Object.keys(check(loop))).toEqual(["/name"]);
  });
  it("asks for a statement, a schedule's text and parameter names, but leaves cron to the server", () => {
    const p = check(
      form((v) => {
        v.tasks[0]!.statements = [" "];
        v.triggers[0]!.expression = "";
        v.triggers.push({ expression: "0 25 * * *", timeZone: "Mars/Olympus", overlap: "skip" });
        v.parameters.push({ name: "run.date", value: "today" }, { name: "", value: "x" });
      }),
    );
    expect(Object.keys(p)).toEqual([
      "/definition/tasks/0/statements",
      "/definition/triggers/0/expression",
      "/definition/parameters/1",
      "/definition/parameters/2",
    ]);
  });
});

describe("server problems", () => {
  it("are read by pointer, a bare field as a pointer too, and anything else is skipped", () => {
    expect(
      serverProblems([
        { field: "/definition/triggers/0/time_zone", problem: "unknown time zone" },
        { field: "name", problem: "is taken" },
        { field: 3 },
        "x",
      ]),
    ).toEqual({ "/definition/triggers/0/time_zone": "unknown time zone", "/name": "is taken" });
    expect(serverProblems({ limit: 3 })).toEqual({});
  });
  it("of a list field include those of its items", () => {
    const p = { "/definition/tasks/1/after/0": "a", "/definition/tasks/1/after": "b", "/definition/tasks/10/key": "c" };
    expect(problemsUnder(p, "/definition/tasks/1/after")).toEqual(["a", "b"]);
  });
});

describe("unclaimed", () => {
  it("is every problem the form has no field for", () => {
    const v = form(() => undefined);
    const drawn = [
      "/name",
      "/definition/tasks",
      "/definition/tasks/0/kind",
      "/definition/tasks/0/statements/1",
      "/definition/tasks/1/file",
      "/definition/tasks/1/after/0",
      "/definition/triggers",
      "/definition/triggers/0/time_zone",
      "/definition/compute",
    ];
    const not = [
      "/definition",
      "/run_as",
      "/definition/tasks/0/file",
      "/definition/tasks/1/run_if",
      "/definition/tasks/7/key",
      "/definition/triggers/0/overlap",
      "/definition/parameters/run.date",
    ];
    const p = Object.fromEntries([...drawn, ...not].map((k) => [k, "x"]));
    expect(unclaimed(p, v).map(([k]) => k)).toEqual(not);
  });
});

describe("patchOf", () => {
  it("sends nothing when nothing changed", () => {
    expect(patchOf(jobForm(JOB), JOB)).toEqual({});
  });
  it("sends a rename alone, so it makes no version", () => {
    expect(
      patchOf(
        form((v) => (v.name = "device_stats")),
        JOB,
      ),
    ).toEqual({ name: "device_stats" });
  });
  it("sends a changed definition whole", () => {
    const patch = patchOf(
      form((v) => (v.tasks[0]!.retries = "2")),
      JOB,
    );
    expect(Object.keys(patch)).toEqual(["definition"]);
    expect(patch.definition?.tasks).toHaveLength(2);
  });
});

describe("task list edits", () => {
  it("offer every other valid key to run after", () => {
    const v = form((v) => v.tasks.push(emptyTask("Bad key")));
    expect(afterChoices(v, 0)).toEqual(["aggregate"]);
  });
  it("keep the graph when a key is renamed", () => {
    const v = form();
    v.tasks[0]!.key = "load";
    settleKeys(v);
    expect(v.tasks[1]?.after).toEqual(["load"]);
  });
  it("leave the lists alone while two tasks have one key, and follow once that is corrected", () => {
    const v = form();
    v.tasks.push({ ...structuredClone(v.tasks[1]!), key: "check", known: "check", after: ["aggregate"] });
    v.tasks[0]!.key = "aggregate";
    settleKeys(v);
    expect(v.tasks.map((t) => t.after)).toEqual([[], ["extract"], ["aggregate"]]);
    v.tasks[0]!.key = "load";
    settleKeys(v);
    expect(v.tasks.map((t) => t.after)).toEqual([[], ["load"], ["aggregate"]]);
    // A second rename in a row follows too.
    v.tasks[0]!.key = "fetch";
    settleKeys(v);
    expect(v.tasks[1]?.after).toEqual(["fetch"]);
  });
  it("keep the other tasks' lists when a task with a key typed twice is removed", () => {
    const v = form();
    v.tasks.push({ ...structuredClone(v.tasks[1]!), key: "extract", known: "check", after: [] });
    settleKeys(v);
    removeTask(v, 2);
    expect(v.tasks[1]?.after).toEqual(["extract"]);
  });
  it("send back a task's run_if, which the form does not show, while it follows a task", () => {
    const saved = structuredClone(JOB);
    saved.definition.tasks[1]!.run_if = "any_failed";
    const v = jobForm(saved);
    v.tasks[0]!.retries = "2";
    expect(patchOf(v, saved).definition?.tasks[1]?.run_if).toBe("any_failed");
    v.tasks[1]!.after = [];
    expect(definitionOf(v).tasks[1]).not.toHaveProperty("run_if");
  });
  it("send back a SQL task's capture_result, which the form does not show", () => {
    const saved = structuredClone(JOB);
    saved.definition.tasks[0]!.capture_result = true;
    const v = jobForm(saved);
    v.tasks[0]!.retries = "2";
    expect(patchOf(v, saved).definition?.tasks[0]?.capture_result).toBe(true);
    v.tasks[0]!.kind = "python";
    expect(definitionOf(v).tasks[0]).not.toHaveProperty("capture_result");
  });
  it("send back a run_job task's job and parameters", () => {
    const saved = structuredClone(JOB);
    saved.definition.tasks[1] = { key: "child", kind: "run_job", job: "nightly", parameters: { day: "today" } };
    const v = jobForm(saved);
    expect(patchOf(v, saved)).toEqual({});
    expect(definitionOf(v).tasks[1]).toMatchObject({ job: "nightly", parameters: { day: "today" } });
  });
  it("drop a removed task from every after list", () => {
    const v = form();
    removeTask(v, 0);
    expect(v.tasks.map((t) => [t.key, t.after])).toEqual([["aggregate", []]]);
  });
});

describe("a condition task and a task on its branch", () => {
  const form = (): JobFormValues => ({
    ...emptyJobForm(),
    name: "n",
    tasks: [
      emptyTask("load"),
      { ...emptyTask("check"), kind: "condition", expression: "params.a == 'b'", after: ["load"] },
      { ...emptyTask("full"), statements: ["SELECT 1"], after: ["check"], when: { check: true } },
    ],
  });

  it("are sent back with the expression and `when`", () => {
    const [, check, full] = definitionOf(form()).tasks;
    expect(check).toMatchObject({ kind: "condition", expression: "params.a == 'b'" });
    expect(check).not.toHaveProperty("statements");
    expect(full?.when).toEqual({ check: true });
  });

  it("come back from a saved job with nothing to send", () => {
    const saved = structuredClone(JOB);
    saved.definition = definitionOf(form());
    const v = jobForm(saved);
    expect(v.tasks[1]).toMatchObject({ kind: "condition", expression: "params.a == 'b'" });
    expect(v.tasks[2]?.when).toEqual({ check: true });
    expect(patchOf(v, saved)).toEqual({});
  });

  it("keep `when` on a renamed condition and drop it with the dependency", () => {
    const v = form();
    v.tasks[1]!.key = "gate";
    settleKeys(v);
    expect(definitionOf(v).tasks[2]?.when).toEqual({ gate: true });
    v.tasks[2]!.after = [];
    expect(definitionOf(v).tasks[2]).not.toHaveProperty("when");
  });
});

describe("an ingest task", () => {
  const ingest = {
    source: { connection: "shop_db" },
    into: "main.shop",
    streams: [{ table: "public.orders", mode: "full" }],
  };
  const job: Job = { ...JOB, definition: { tasks: [{ key: "load_shop", kind: "ingest", ingest }] } };

  it("keeps its kind and its definition through the form", () => {
    const v = jobForm(job);
    expect(v.tasks[0]?.kind).toBe("ingest");
    expect(check(v)).toEqual({});
    expect(definitionOf(v).tasks[0]).toMatchObject({ kind: "ingest", ingest });
    expect(patchOf(v, job)).toEqual({});
  });

  it("drops the definition when the task becomes another kind", () => {
    const v = jobForm(job);
    const [task] = v.tasks;
    if (task) Object.assign(task, { kind: "sql", statements: ["SELECT 1"] });
    expect(definitionOf(v).tasks[0]).not.toHaveProperty("ingest");
  });

  it("leaves the server's problems under the definition to be shown above the form", () => {
    const p = { "/definition/tasks/0/ingest/into": "name the target schema" };
    expect(unclaimed(p, jobForm(job))).toEqual(Object.entries(p));
  });
});

describe("a container task", () => {
  const own = { image: `registry.example/tool@sha256:${"a".repeat(64)}`, command: ["/bin/tool", "--once"] };
  const job: Job = { ...JOB, definition: { tasks: [{ key: "tool", kind: "container", ...own }] } };

  it("keeps its type, image and command when another field changes", () => {
    const v = jobForm(job);
    expect(v.tasks[0]?.kind).toBe("container");
    expect(check(v)).toEqual({});
    expect(patchOf(v, job)).toEqual({});
    const [task] = v.tasks;
    if (task) task.retries = "2";
    expect(patchOf(v, job).definition?.tasks[0]).toMatchObject({ kind: "container", retries: 2, ...own });
  });

  it("drops both when the task becomes another type", () => {
    const v = jobForm(job);
    const [task] = v.tasks;
    if (task) Object.assign(task, { kind: "sql", statements: ["SELECT 1"] });
    const sent = definitionOf(v).tasks[0];
    expect(sent).not.toHaveProperty("image");
    expect(sent).not.toHaveProperty("command");
  });

  it("leaves the server's problems with its image to be shown above the form", () => {
    const p = { "/definition/tasks/0/image": "name the image by its digest" };
    expect(unclaimed(p, jobForm(job))).toEqual(Object.entries(p));
  });
});

describe("a saved for_each task", () => {
  it("is sent back with its items, concurrency and nested task", () => {
    const each = {
      key: "each",
      kind: "for_each",
      after: ["load"],
      items: { task: "load", value: "days" },
      concurrency: 4,
      task: {},
    };
    const tasks = [{ key: "load", kind: "sql", statements: ["SELECT 1"] }, each];
    const job = { ...JOB, definition: { tasks } } as unknown as typeof JOB;
    const v = jobForm(job);
    expect(definitionOf(v).tasks[1]).toMatchObject(each);
    expect(definitionOf(v).tasks[1]).not.toHaveProperty("statements");
    expect(check(v)).toEqual({});
  });
});

describe("a dbt task", () => {
  const dbt = {
    project: "/Volumes/main/etl/shop",
    command: "run",
    select: "tag:daily",
    exclude: "stg_old",
    full_refresh: true,
    target_catalog: "main",
    target_schema: "marts",
    vars: { day: "{{ day }}", limits: [1, null, { deep: true }] },
    threads: 8,
  };
  const job: Job = { ...JOB, definition: { tasks: [{ key: "models", kind: "dbt", dbt }] } };
  const edited = (edit: (t: JobFormValues["tasks"][number]) => void) => {
    const v = jobForm(job);
    edit(v.tasks[0]!);
    return v;
  };

  it("reads and sends every field as saved, and an unchanged one is no edit", () => {
    expect(definitionOf(jobForm(job)).tasks[0]).toMatchObject({ kind: "dbt", dbt });
    expect(check(jobForm(job))).toEqual({});
    expect(patchOf(jobForm(job), job)).toEqual({});
  });
  it("takes a project in both forms of a volume's path", () => {
    const problem = (project: string) =>
      check(edited((t) => (t.dbt.project = project)))["/definition/tasks/0/dbt/project"];
    for (const path of [
      "/Volumes/main/etl/shop",
      "/Volumes/a/b/c/",
      "/Volumes/a/b/c/x",
      "/Volumes/a/b/c/.x/..y/",
      "vol://main.etl.shop",
      "vol://main.etl.shop/dbt",
      "vol://a.b.c/\uE000",
    ])
      expect(problem(path)).toBeUndefined();
    for (const path of [
      "",
      "/Volumes/a/b",
      "vol://",
      "vol://main",
      "vol://a.b",
      "vol://a..c",
      "vol://a.b.c.d/x",
      "/Volumes/a/b/c/../x",
      "/Volumes/a/b/c/x/.",
      "/Volumes/a/b/c//x",
      "/Volumes/a/b/c//",
      "/Volumes/a/b/c/x//",
      "vol://a.b.c/..",
      "vol://a.b.c/x\\y",
      "vol://a.b.c/x\ny",
      "vol://a.b.\uE000/shop",
      "vol://a.b.\u0378/shop",
      "/Volumes/a/\uE000/c",
      "a.b.c",
    ])
      expect(problem(path)).toBeDefined();
  });
  it("sends only what was filled in", () => {
    const v = emptyJobForm();
    v.name = "shop";
    const t = v.tasks[0]!;
    t.kind = "dbt";
    Object.assign(t.dbt, { project: " /Volumes/main/etl/shop ", target_schema: "marts" });
    expect(check(v)).toEqual({});
    const sent = definitionOf(v).tasks[0]!;
    expect(sent.dbt).toEqual({
      project: "/Volumes/main/etl/shop",
      command: "build",
      target_schema: "marts",
      threads: 4,
    });
    expect(sent).not.toHaveProperty("statements");
  });
  it("sends no full refresh with a command that takes none, and none of it for another type", () => {
    expect(definitionOf(edited((t) => (t.dbt.command = "test"))).tasks[0]?.dbt).not.toHaveProperty("full_refresh");
    const other = edited((t) => Object.assign(t, { kind: "sql", statements: ["SELECT 1"] }));
    expect(definitionOf(other).tasks[0]).not.toHaveProperty("dbt");
  });
  it("names each problem at the server's pointer, all of which the form has", () => {
    const v = edited((t) => {
      Object.assign(t.dbt, { project: "shop", target_schema: " ", vars: "[1]" });
      t.timeoutMin = "16";
    });
    const p = check(v);
    expect(Object.keys(p).sort()).toEqual([
      "/definition/tasks/0/dbt/project",
      "/definition/tasks/0/dbt/target_schema",
      "/definition/tasks/0/dbt/vars",
      "/definition/tasks/0/timeout_seconds",
    ]);
    expect(unclaimed({ ...p, "/definition/tasks/0/dbt/threads": "no" }, v)).toEqual([]);
    expect(unclaimed({ "/definition/tasks/0/dbt": "missing" }, v)).toEqual([["/definition/tasks/0/dbt", "missing"]]);
    expect(check(edited((t) => (t.timeoutMin = "15")))).toEqual({});
  });
});
