// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  afterChoices,
  check,
  definitionOf,
  emptyJobForm,
  emptyTask,
  emptyTrigger,
  problemsUnder,
  removeTask,
  serverProblems,
  unclaimed,
  settleKeys,
  type JobFormValues,
} from "./form";
import { rebase as rebased } from "./rebase.ts";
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
  it("start a new job with one SQL task, no schedule and no compute chosen yet", () => {
    expect(emptyJobForm()).toMatchObject({ tasks: [{ key: "main", kind: "sql" }], triggers: [], compute: "" });
    expect(definitionOf(emptyJobForm()).compute).toBe("auto");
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
  it("offer the valid keys of the tasks that do not wait for this one", () => {
    const v = form((v) => v.tasks.push(emptyTask("Bad key"), emptyTask("other")));
    expect(afterChoices(v, 0)).toEqual(["other"]);
    expect(afterChoices(v, 1)).toEqual([v.tasks[0]!.key, "other"]);
    // Through another task too, and a circle that was saved ends.
    v.tasks[3]!.after = ["aggregate"];
    expect(afterChoices(v, 0)).toEqual([]);
    v.tasks[0]!.after = ["other"];
    expect(afterChoices(v, 0)).toEqual([]);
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
  it("send back what the form does not show of the definition, such as when the job pauses itself", () => {
    for (const pause_after_failures of [0, 20]) {
      const saved = { ...JOB, definition: { ...JOB.definition, pause_after_failures } };
      const v = jobForm(saved);
      expect(patchOf(v, saved)).toEqual({});
      v.timeoutMin = "5";
      expect(patchOf(v, saved).definition).toMatchObject({ pause_after_failures, timeout_seconds: 300 });
    }
  });
  it("send back a container task as it was saved", () => {
    const saved = structuredClone(JOB);
    const container = { image: "registry.example/tool@sha256:00", command: ["tool", "--day", "today"] };
    saved.definition.tasks[1] = { key: "export", kind: "container", after: ["extract"], ...container };
    const v = jobForm(saved);
    v.tasks[0]!.retries = "2";
    expect(check(v)).toEqual({});
    expect(patchOf(v, saved).definition?.tasks[1]).toMatchObject({ kind: "container", ...container });
    const p = { "/definition/tasks/1/image": "pin the image by its digest" };
    expect(unclaimed(p, v)).toEqual(Object.entries(p));
    v.tasks[1]!.kind = "sql";
    expect(definitionOf(v).tasks[1]).not.toHaveProperty("image");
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

describe("triggers that are no schedule", () => {
  // The API's schema names only `cron`; the server has these too.
  const events = [
    { kind: "file_arrived", path: "/Volumes/main/sales/in", glob: "*.csv", min_interval_seconds: 60 },
    { kind: "job_finished", job: "job_nightly", states: ["succeeded"] },
  ] as unknown as NonNullable<Job["definition"]["triggers"]>;

  it.each(events)("$kind is kept as saved, also when something else changes", (event) => {
    const job: Job = { ...JOB, definition: { ...JOB.definition, triggers: [event] } };
    const v = jobForm(job);
    expect(check(v)).toEqual({});
    expect(patchOf(v, job)).toEqual({});
    v.timeoutMin = "5";
    v.triggers.push(emptyTrigger("UTC"));
    expect(patchOf(v, job).definition?.triggers).toEqual([
      event,
      { kind: "cron", expression: "0 2 * * *", time_zone: "UTC", overlap: "skip" },
    ]);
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

describe("rebase: a save after someone else's", () => {
  const rebase = (...of: Parameters<typeof rebased>) => rebased(...of).values;
  const theirs = (change: (d: typeof JOB.definition) => void, name = JOB.name) => {
    const fresh = { ...structuredClone(JOB), name, version: JOB.version + 1 };
    change(fresh.definition);
    return fresh;
  };
  it("sends a new name alone, and none of the older definition", () => {
    const fresh = theirs((d) => {
      Object.assign(d, { pause_after_failures: 5, timeout_seconds: 900 });
      d.tasks[1]!.run_if = "any_failed";
    });
    const v = { ...jobForm(JOB), name: "renamed" };
    expect(patchOf(rebase(v, JOB, fresh), fresh)).toEqual({ name: "renamed" });
  });
  it("keeps their name when only a step was changed here", () => {
    const fresh = theirs(() => undefined, "theirs");
    const v = jobForm(JOB);
    v.tasks[0]!.retries = "7";
    const patch = patchOf(rebase(v, JOB, fresh), fresh);
    expect(patch.name).toBeUndefined();
    expect(patch.definition?.tasks[0]?.retries).toBe(7);
  });
  it("puts a change to a step on the step as they saved it, also when it has another key here", () => {
    const fresh = theirs((d) => {
      Object.assign(d, { pause_after_failures: 5 });
      Object.assign(d.tasks[0]!, { retries: 4, capture_result: true });
      d.tasks[1]!.run_if = "any_failed";
    });
    const v = jobForm(JOB);
    v.tasks[0]!.key = "renamed";
    settleKeys(v);
    v.tasks[0]!.statements = ["SELECT 2"];
    const now = patchOf(rebase(v, JOB, fresh), fresh).definition;
    expect(now).toMatchObject({ pause_after_failures: 5 });
    expect(now?.tasks[0]).toMatchObject({
      key: "renamed",
      statements: ["SELECT 2"],
      retries: 4,
      capture_result: true,
    });
    expect(now?.tasks[1]).toMatchObject({ after: ["renamed"], run_if: "any_failed" });
  });
  it("takes what a step follows and its branch together: theirs, unless one of them was changed here", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 0"] },
      { key: "a", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "b", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "c", kind: "sql", statements: ["SELECT 1"], after: ["a"], when: { a: true } },
    ];
    const moved = structuredClone(before);
    Object.assign(moved.definition.tasks[3]!, { after: ["b"], when: { b: false } });
    const saved = (edit: (v: JobFormValues) => void, fresh = moved) => {
      const v = jobForm(before);
      edit(v);
      settleKeys(v);
      return patchOf(rebase(v, before, fresh), fresh).definition?.tasks.at(-1);
    };
    expect(saved((v) => (v.tasks[3]!.retries = "3"))).toMatchObject({ after: ["b"], when: { b: false }, retries: 3 });
    // By the name their step has here.
    expect(saved((v) => (v.tasks[2]!.key = "check"))).toMatchObject({ after: ["check"], when: { check: false } });
  });
  it("keeps the branch they put a step on when it follows one more here, and what was taken out here stays out", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 0"] },
      { key: "a", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "b", kind: "sql", statements: ["SELECT 1"] },
      { key: "c", kind: "sql", statements: ["SELECT 1"], after: ["a"] },
    ];
    const fresh = structuredClone(before);
    fresh.definition.tasks[3]!.when = { a: true };
    const last = (after: string[], on = fresh) => {
      const v = jobForm(before);
      v.tasks[3]!.after = after;
      return patchOf(rebase(v, before, on), on).definition?.tasks[3];
    };
    expect(last(["a", "b"])).toMatchObject({ after: ["a", "b"], when: { a: true } });
    expect(last(["b"])).toMatchObject({ after: ["b"] });
    expect(last(["b"])).not.toHaveProperty("when");
    // They took the one out, here another was put in.
    const out = structuredClone(before);
    out.definition.tasks[3]!.after = [];
    expect(last(["a", "b"], out)).toMatchObject({ after: ["b"] });
  });
  it("brings the step they added, and the branch it guards another one by", () => {
    const fresh = theirs((d) => {
      d.tasks.splice(1, 0, { key: "check", kind: "condition", expression: "1 = 1", after: ["extract"] });
      Object.assign(d.tasks[2]!, { after: ["check"], when: { check: true } });
    });
    const merged = (edit: (v: JobFormValues) => void) => {
      const v = form(edit);
      settleKeys(v);
      return patchOf(rebase(v, JOB, fresh), fresh).definition?.tasks;
    };
    const tasks = merged((v) => (v.tasks[1]!.file = "jobs/mine.py"));
    expect(tasks?.map((t) => t.key)).toEqual(["extract", "check", "aggregate"]);
    expect(tasks?.[1]).toMatchObject({ expression: "1 = 1", after: ["extract"] });
    expect(tasks?.[2]).toMatchObject({ file: "jobs/mine.py", after: ["check"], when: { check: true } });
    // One that is new here has the name already.
    const two = merged((v) => v.tasks.push(emptyTask("check")));
    expect(two?.map((t) => t.key)).toEqual(["extract", "check_2", "aggregate", "check"]);
    expect(two?.[2]).toMatchObject({ after: ["check_2"], when: { check_2: true } });
    // Behind a step that has another name here.
    expect(merged((v) => (v.tasks[0]!.key = "load"))?.[1]).toMatchObject({ key: "check", after: ["load"] });
  });
  it("leaves out a step removed here, unless a step of theirs follows it by now", () => {
    const check = {
      key: "check",
      kind: "condition" as const,
      expression: "tasks.extract.state == 'succeeded'",
      after: ["extract"],
    };
    const before = structuredClone(JOB);
    before.definition.tasks.push(check);
    const keys = (fresh: Job) => {
      const v = jobForm(before);
      removeTask(v, 2);
      v.tasks[0]!.retries = "3";
      return rebase(v, before, fresh).tasks.map((t) => t.key);
    };
    expect(keys({ ...structuredClone(before), version: 9 })).toEqual(["extract", "aggregate"]);
    const fresh = structuredClone(before);
    Object.assign(fresh.definition.tasks[1]!, { after: ["check"], when: { check: true } });
    expect(keys(fresh)).toEqual(["extract", "aggregate", "check"]);
  });
  it("leaves out a step they removed, and takes the other kind they made one, unless it was changed here", () => {
    const fresh = theirs((d) => {
      d.tasks = [{ key: "extract", kind: "run_job", job: "other" }];
    });
    const v = form((f) => f.tasks.push(emptyTask("more")));
    const out = rebase(v, JOB, fresh).tasks;
    expect(out.map((t) => [t.key, t.kind])).toEqual([
      ["extract", "run_job"],
      ["more", "sql"],
    ]);
    // A step here follows it.
    v.tasks[2]!.after = ["aggregate"];
    expect(rebase(v, JOB, fresh).tasks.map((t) => t.key)).toEqual(["extract", "aggregate", "more"]);
  });
  it("merges the schedules and the parameters", () => {
    const cron = (expression: string) => ({
      kind: "cron" as const,
      expression,
      time_zone: "UTC",
      overlap: "skip" as const,
    });
    const before = structuredClone(JOB);
    before.definition.triggers = [cron("1 * * * *"), cron("2 * * * *"), cron("3 * * * *")];
    before.definition.parameters = { a: "1", b: "1", c: "1" };
    const fresh = structuredClone(before);
    fresh.definition.triggers = [cron("11 * * * *"), cron("2 * * * *"), cron("33 * * * *"), cron("4 * * * *")];
    fresh.definition.parameters = { a: "2", c: "1", d: "1" };
    const v = jobForm(before);
    v.triggers[2]!.expression = "30 * * * *";
    v.triggers.splice(1, 1);
    v.parameters[2]!.value = "3";
    v.parameters.push({ name: "", value: "half typed" });
    const out = rebase(v, before, fresh);
    // The third was changed by both: nothing says that it is the same one, so both stand there to choose from.
    expect(out.triggers.map((t) => t.expression)).toEqual(["11 * * * *", "33 * * * *", "4 * * * *", "30 * * * *"]);
    expect(out.parameters).toEqual([
      { name: "a", value: "2" },
      { name: "c", value: "3" },
      { name: "", value: "half typed" },
      { name: "d", value: "1" },
    ]);
  });
  it.each([
    { what: "one removed by both, the other changed by them", theirs: ["22"], mine: ["2"], out: ["22"] },
    { what: "one removed here and changed by them", theirs: ["11", "2"], mine: ["2"], out: ["11", "2"] },
    { what: "one they put before the other, removed here", theirs: ["7", "11"], mine: [], out: ["7", "11"] },
    { what: "both changed by both alike", theirs: ["5", "6"], mine: ["5", "6"], out: ["5", "6"] },
    { what: "one removed by them, one new here", theirs: ["2"], mine: ["1", "2", "9"], out: ["2", "9"] },
    { what: "the order is theirs", theirs: ["2", "1"], mine: ["1", "2"], out: ["2", "1"] },
    { what: "theirs too with one changed here", theirs: ["2", "7", "1"], mine: ["5", "2"], out: ["2", "7", "5"] },
    { what: "two changed here alike", theirs: ["2", "1"], mine: ["5", "5"], out: ["5", "5"] },
    { what: "changed by both alike, the old one behind", theirs: ["5", "2", "1"], mine: ["5", "2"], out: ["5", "2"] },
    { what: "changed by both alike, moved by them", theirs: ["2", "5"], mine: ["5", "2"], out: ["2", "5"] },
    {
      what: "new here in front, at the end there",
      theirs: ["1", "2", "5"],
      mine: ["5", "1", "2"],
      out: ["5", "1", "2"],
    },
  ])("loses no schedule of theirs: $what", ({ theirs, mine, out }) => {
    const job = (hours: string[]): Job => ({
      ...JOB,
      definition: {
        ...JOB.definition,
        triggers: hours.map((h) => ({ kind: "cron", expression: `0 ${h} * * *`, time_zone: "UTC", overlap: "skip" })),
      },
    });
    const merged = rebase(jobForm(job(mine)), job(["1", "2"]), job(theirs));
    expect(merged.triggers.map((t) => t.expression.split(" ")[1])).toEqual(out);
  });
  it("takes blanks around a text for no change, as a save leaves them out", () => {
    const cron = (expression: string) => ({
      kind: "cron" as const,
      expression,
      time_zone: "UTC",
      overlap: "skip" as const,
    });
    const before = structuredClone(JOB);
    before.definition.triggers = [cron("0 1 * * *")];
    const fresh = structuredClone(before);
    fresh.definition.triggers = [cron("0 5 * * *")];
    fresh.definition.tasks[0]!.statements = ["SELECT 9"];
    const v = jobForm(before);
    v.triggers[0]!.expression = "0 5 * * * ";
    v.tasks[0]!.statements = v.tasks[0]!.statements.map((s) => `${s}\n`).concat("");
    v.timeoutMin = ` ${v.timeoutMin}`;
    expect(patchOf(rebase(v, before, fresh), fresh)).toEqual({});
  });
  it("keeps a step that is new here, and one they removed or made another kind while it was changed here", () => {
    const fresh = theirs((d) => {
      d.tasks = [{ key: "extract", kind: "run_job", job: "other" }];
    });
    const v = jobForm(JOB);
    v.tasks[0]!.statements = ["SELECT 2"];
    v.tasks[1]!.file = "mine.py";
    v.tasks.push(emptyTask("more"));
    const out = rebase(v, JOB, fresh);
    expect(out.tasks).toEqual(v.tasks);
  });
  it("keeps a step they made another kind behind its guard when it was changed here", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 1"] },
      { key: "ok", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "load", kind: "sql", statements: ["SELECT 2"], after: ["ok", "up"], when: { ok: true } },
    ] as typeof before.definition.tasks;
    for (const gone of [false, true]) {
      const on = structuredClone(before);
      on.definition.tasks[2] = { key: "load", kind: "run_job", job: "other", after: ["up"], run_if: "all_done" };
      if (gone) on.definition.tasks.splice(1, 1);
      const v = jobForm(before);
      v.tasks[2]!.statements = ["SELECT 3"];
      const tasks = patchOf(rebase(v, before, on), on).definition?.tasks;
      expect(tasks?.map((t) => t.key).sort()).toEqual(["load", "ok", "up"]);
      const load = tasks?.find((t) => t.key === "load");
      expect(load).toMatchObject({ kind: "sql", statements: ["SELECT 3"], after: ["ok", "up"], when: { ok: true } });
      expect(load?.run_if).toBeUndefined();
    }
  });
  it("frees a step kept here from a condition they made another kind, and says so", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 1"] },
      { key: "ok", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "load", kind: "sql", statements: ["SELECT 2"], after: ["ok"], when: { ok: true } },
    ] as typeof before.definition.tasks;
    const on = structuredClone(before);
    on.definition.tasks[1] = { key: "ok", kind: "sql", statements: ["SELECT 5"], after: ["up"] };
    on.definition.tasks[2] = { key: "load", kind: "run_job", job: "other", after: ["ok"] };
    const v = jobForm(before);
    v.tasks[2]!.statements = ["SELECT 3"];
    const out = rebased(v, before, on);
    const load = definitionOf(out.values).tasks[2];
    expect(load).toMatchObject({ key: "load", kind: "sql", statements: ["SELECT 3"], after: ["ok"] });
    expect(load?.when).toBeUndefined();
    expect(out.said).toContain("Step load ran only for one result of the condition ok.");
  });
  it("keeps all of a step they made another kind through the next conflict too", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 1"] },
      { key: "ok", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "load", kind: "run_job", job: "other", parameters: { day: "1" }, after: ["ok"], when: { ok: true } },
    ] as typeof before.definition.tasks;
    const on = structuredClone(before);
    on.definition.tasks[2] = { key: "load", kind: "sql", statements: ["SELECT 5"], after: ["ok"], when: { ok: false } };
    on.definition.tasks[2].run_if = "all_done";
    const again = structuredClone(on);
    again.definition.tasks[0]!.statements = ["SELECT 9"];
    const v = jobForm(before);
    v.tasks[2]!.retries = "3";
    const tasks = definitionOf(rebase(rebase(v, before, on), on, again)).tasks;
    expect(tasks[0]?.statements).toEqual(["SELECT 9"]);
    expect(tasks[2]).toMatchObject({ kind: "run_job", job: "other", parameters: { day: "1" }, when: { ok: true } });
    expect([tasks[2]?.retries, tasks[2]?.run_if]).toEqual([3, undefined]);
  });
  it("keeps a loop as it is that they removed, also when its old name is another step's by the next conflict", () => {
    const before = structuredClone(JOB);
    const loop = {
      key: "each",
      kind: "for_each",
      after: ["up"],
      items: ["a", "b"],
      task: { kind: "sql", statements: ["SELECT :item"] },
    };
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 1"] },
      loop as unknown as (typeof before.definition.tasks)[number],
    ];
    const on = structuredClone(before);
    on.definition.tasks.pop();
    const again = structuredClone(on);
    again.definition.tasks.push({ key: "each", kind: "sql", statements: ["SELECT 5"], after: ["up"] });
    const v = jobForm(before);
    v.tasks[1]!.key = "mine";
    settleKeys(v);
    // Each conflict after that one is on the version the last one showed.
    const third = structuredClone(again);
    third.definition.tasks[1]!.statements = ["SELECT 6"];
    const two = rebase(rebase(v, before, on), on, again);
    for (const [out, sql] of [
      [two, "SELECT 5"],
      [rebase(two, again, third), "SELECT 6"],
    ] as const) {
      const tasks = definitionOf(out).tasks;
      expect(tasks.map((t) => t.key).sort()).toEqual(["each", "mine", "up"]);
      expect(tasks.find((t) => t.key === "mine")).toMatchObject({ ...loop, key: "mine" });
      expect(tasks.find((t) => t.key === "each")).toMatchObject({ kind: "sql", statements: [sql], after: ["up"] });
      expect(check(out)).toEqual({});
    }
  });
  it("has a loop kept here once when they put it back, also when its list comes from a step renamed here", () => {
    const before = structuredClone(JOB);
    const tasks = [
      { key: "src", kind: "sql", statements: ["SELECT 1"], capture_result: true },
      {
        key: "each",
        kind: "for_each",
        after: ["src"],
        items: { task: "src", value: "days" },
        task: { kind: "sql", statements: ["SELECT :item"] },
      },
    ] as unknown as typeof before.definition.tasks;
    before.definition.tasks = tasks;
    const on = structuredClone(before);
    on.definition.tasks.pop();
    const v = jobForm(before);
    v.tasks[0]!.key = "mine";
    settleKeys(v);
    v.tasks.push({ ...emptyTask("last"), statements: ["SELECT 2"], after: ["each"] });
    const out = definitionOf(rebase(rebase(v, before, on), on, before)).tasks;
    expect(out.map((t) => [t.key, t.after])).toEqual([
      ["mine", []],
      ["each", ["mine"]],
      ["last", ["each"]],
    ]);
    expect(out[1]?.items).toEqual({ task: "mine", value: "days" });
  });
  it("does not take two steps for one that are behind different conditions of one name", () => {
    const before = structuredClone(JOB);
    const up = { key: "up", kind: "sql", statements: ["SELECT 1"] };
    const behind = (key: string, state: string) => [
      { key, kind: "condition", expression: `tasks.up.state == '${state}'`, after: ["up"] },
      { key: "load", kind: "sql", statements: ["SELECT 2"], after: [key], when: { [key]: true } },
    ];
    const as = (...tasks: unknown[]) => {
      const job = structuredClone(before);
      job.definition.tasks = tasks as typeof before.definition.tasks;
      return job;
    };
    const first = as(up, ...behind("ok", "succeeded"));
    const gone = as(up);
    const v = jobForm(first);
    v.tasks[1]!.key = "check";
    v.tasks[2]!.retries = "3";
    settleKeys(v);
    const kept = rebase(v, first, gone);
    const ends = (on: Job) =>
      definitionOf(rebase(kept, gone, on))
        .tasks.slice(1)
        .map((t) => [t.key, t.expression ?? t.when])
        .sort();
    const other = as(up, ...behind("check", "failed"));
    Object.assign(other.definition.tasks[2]!, { retries: 3 });
    expect(ends(other)).toEqual([
      ["check", "tasks.up.state == 'succeeded'"],
      ["check_2", "tasks.up.state == 'failed'"],
      ["load", { check: true }],
      ["load_2", { check_2: true }],
    ]);
    // The same condition too, in whatever order they stand: then each is there once.
    const alike = as(...[up, ...behind("check", "succeeded")].reverse());
    Object.assign(alike.definition.tasks[0]!, { retries: 3 });
    expect(ends(alike)).toEqual([
      ["check", "tasks.up.state == 'succeeded'"],
      ["load", { check: true }],
    ]);
  });
  it("has a condition once that both renamed and changed alike, also when the step it reads got another name", () => {
    const as = (up: string, key: string, state: string) => {
      const job = structuredClone(JOB);
      job.definition.tasks = [
        { key: up, kind: "sql", statements: ["SELECT 1"] },
        { key, kind: "condition", expression: `tasks.${up}.state == '${state}'`, after: [up] },
      ] as typeof job.definition.tasks;
      return job;
    };
    const was = as("up", "ok", "succeeded");
    const v = jobForm(was);
    v.tasks[0]!.key = "mine";
    v.tasks[1]!.key = "check";
    settleKeys(v);
    v.tasks[1]!.expression = "tasks.mine.state == 'failed'";
    for (const up of ["up", "got"])
      expect(
        definitionOf(rebase(v, was, as(up, "check", "failed"))).tasks.map((t) => [t.key, t.after, t.expression]),
      ).toEqual([
        ["mine", [], undefined],
        ["check", ["mine"], "tasks.mine.state == 'failed'"],
      ]);
  });
  it("does not take a new step with the old name of one they renamed for that one", () => {
    const as = (up: string, key: string, ...more: unknown[]) => {
      const job = structuredClone(JOB);
      job.definition.tasks = [
        { key: up, kind: "sql", statements: ["SELECT 1"] },
        ...more,
        { key, kind: "condition", expression: `tasks.${up}.state == 'succeeded'`, after: [up] },
      ] as typeof job.definition.tasks;
      return job;
    };
    const was = as("src", "ok");
    const v = jobForm(was);
    v.tasks[0]!.key = "mine";
    v.tasks[1]!.key = "check";
    settleKeys(v);
    v.tasks.push({ ...emptyTask("src"), statements: ["SELECT 9"] });
    Object.assign(v.tasks[1]!, { expression: "tasks.src.state == 'failed'", after: ["src"] });
    const on = as("got", "check", {
      key: "load",
      kind: "sql",
      statements: ["SELECT 2"],
      after: ["check"],
      when: { check: true },
    });
    on.definition.tasks[2]!.expression = "tasks.got.state == 'failed'";
    const out = definitionOf(rebase(v, was, on)).tasks;
    const load = out.find((t) => t.key === "load");
    const guard = out.find((t) => t.key === load?.after?.[0]);
    expect(guard).toMatchObject({ expression: "tasks.mine.state == 'failed'", after: ["mine"] });
    expect(load?.when).toEqual({ [guard!.key]: true });
    expect(out.find((t) => t.key === "check")).toMatchObject({ expression: "tasks.src.state == 'failed'" });
    // Read by both from a step both added alike, it is one.
    const src = { key: "fresh", kind: "sql", statements: ["SELECT 9"] };
    const two = jobForm(was);
    two.tasks[1]!.key = "check";
    settleKeys(two);
    two.tasks.push({ ...emptyTask("fresh"), statements: ["SELECT 9"] });
    Object.assign(two.tasks[1]!, { expression: "tasks.fresh.state == 'failed'", after: ["fresh"] });
    const both = as("src", "check", src);
    Object.assign(both.definition.tasks[2]!, { expression: "tasks.fresh.state == 'failed'", after: ["fresh"] });
    expect(
      definitionOf(rebase(two, was, both))
        .tasks.map((t) => t.key)
        .sort(),
    ).toEqual(["check", "fresh", "src"]);
  });
  it("does not take a new step for one they only renamed, whose new name it has", () => {
    const as = (up: string, key: string, ...more: unknown[]) => {
      const job = structuredClone(JOB);
      job.definition.tasks = [
        { key: up, kind: "sql", statements: ["SELECT 1"] },
        { key, kind: "condition", expression: `tasks.${up}.state == 'succeeded'`, after: [up] },
        ...more,
      ] as typeof job.definition.tasks;
      return job;
    };
    const was = as("src", "ok");
    const v = jobForm(was);
    v.tasks[0]!.key = "mine";
    v.tasks[1]!.key = "check";
    settleKeys(v);
    v.tasks.push({ ...emptyTask("got"), statements: ["SELECT 1"] });
    Object.assign(v.tasks[1]!, { expression: "tasks.got.state == 'failed'", after: ["got"] });
    const load = { key: "load", kind: "sql", statements: ["SELECT 2"], after: ["check"], when: { check: true } };
    const on = as("got", "check", load);
    on.definition.tasks[1]!.expression = "tasks.got.state == 'failed'";
    const out = definitionOf(rebase(v, was, on)).tasks;
    const guard = out.find((t) => t.key === out.find((o) => o.key === "load")?.after?.[0]);
    expect(guard).toMatchObject({ expression: "tasks.mine.state == 'failed'", after: ["mine"] });
    expect(out.find((t) => t.key === "check")).toMatchObject({ after: ["got"] });
  });
  it.each(["b", "a"])("knows a condition both added alike on %s, and one both renamed that reads it", (up) => {
    const reads = (key: string, on: string) => ({
      key,
      kind: "condition",
      expression: `tasks.${on}.state == 'succeeded'`,
      after: [on],
    });
    const as = (...more: unknown[]) => {
      const job = structuredClone(JOB);
      job.definition.tasks = [
        { key: "a", kind: "sql", statements: ["SELECT 1"] },
        { key: "b", kind: "sql", statements: ["SELECT 2"] },
        ...more,
      ] as typeof job.definition.tasks;
      return job;
    };
    const was = as(reads("ok", "a"));
    const on = as(reads("fresh", up), reads("check", "fresh"), {
      key: "load",
      kind: "sql",
      statements: ["INSERT INTO t SELECT 1"],
      after: ["check"],
    });
    const v = jobForm(was);
    v.tasks[2]!.key = "check";
    settleKeys(v);
    Object.assign(v.tasks[2]!, { expression: "tasks.fresh.state == 'succeeded'", after: ["fresh"] });
    v.tasks.push(
      { ...emptyTask("fresh"), kind: "condition", expression: `tasks.${up}.state == 'succeeded'`, after: [up] },
      { ...emptyTask("load"), statements: ["INSERT INTO t SELECT 1"], after: ["check"] },
    );
    const out = definitionOf(rebase(v, was, on)).tasks;
    expect(out.map((t) => t.key).sort()).toEqual(["a", "b", "check", "fresh", "load"]);
    expect(out.find((t) => t.key === "check")).toMatchObject({ after: ["fresh"] });
    expect(out.find((t) => t.key === "load")).toMatchObject({ after: ["check"] });
  });
  it("does not take a renamed step for a new one because another one of theirs has its name here", () => {
    const sql = (key: string, text: string, ...after: string[]) => ({ key, kind: "sql", statements: [text], after });
    const as = (...tasks: unknown[]) => {
      const job = structuredClone(JOB);
      job.definition.tasks = tasks as typeof job.definition.tasks;
      return job;
    };
    const was = as(sql("src", "SELECT 1"), sql("publish", "INSERT INTO t SELECT 1", "src"));
    const on = as(
      sql("got", "SELECT 1"),
      sql("mine", "DELETE FROM old"),
      sql("publish", "INSERT INTO t SELECT 1", "got"),
    );
    const v = jobForm(was);
    v.tasks[0]!.key = "mine";
    settleKeys(v);
    Object.assign(v.tasks[0]!, { statements: ["SELECT 2"] });
    v.tasks.push({ ...emptyTask("got"), statements: ["SELECT 1"] });
    const out = definitionOf(rebase(v, was, on)).tasks;
    const publish = out.find((t) => t.key === "publish");
    expect(out.find((t) => t.key === publish?.after?.[0])).toMatchObject({ statements: ["SELECT 2"] });
  });
  it.each([
    ["changed how often it is tried", { retries: 4 }, ["gate", "mine", "copy"]],
    ["changed when it runs", { run_if: "all_done" as const }, ["gate", "mine", "copy"]],
    ["changed what it does", { statements: ["INSERT INTO t SELECT 5"] }, ["gate", "mine_2", "copy", "mine"]],
  ])(
    "keeps a step behind its guard when both gave it one name and made a copy without one, and they %s",
    (_, edit, all) => {
      const before = structuredClone(JOB);
      const src = { kind: "sql" as const, statements: ["INSERT INTO t SELECT 1"] };
      const guard = { after: ["gate"], when: { gate: true } };
      const start = { key: "start", kind: "sql" as const, statements: ["SELECT 0"] };
      const gate = {
        key: "gate",
        kind: "condition" as const,
        expression: "tasks.start.state == 'succeeded'",
        after: ["start"],
      };
      before.definition.tasks = [start, gate, { key: "src", ...src, ...guard }];
      const on = structuredClone(before);
      on.definition.tasks = [start, gate, { key: "mine", ...src, ...guard, ...edit }, { key: "copy", ...src }];
      const v = jobForm(before);
      Object.assign(v.tasks[2]!, { key: "mine", statements: ["INSERT INTO t SELECT 9"] });
      v.tasks.push({ ...emptyTask("copy"), statements: src.statements });
      settleKeys(v);
      const { tasks } = definitionOf(rebase(v, before, on));
      expect(tasks.map((t) => t.key).sort()).toEqual(["start", ...all].sort());
      expect(tasks.find((t) => t.statements?.[0]?.endsWith("9"))).toMatchObject(guard);
      expect(tasks.find((t) => t.key === "copy")).toMatchObject({ ...src, after: [] });
      if (!("statements" in edit)) expect(tasks.find((t) => t.key === "mine")).toMatchObject({ ...guard, ...edit });
    },
  );
  it.each([
    [
      "behind a condition",
      { after: ["gate", "prep"], when: { gate: true } },
      { after: ["gate"], when: { gate: true } },
    ],
    ["behind a step", { after: ["gate", "prep"] }, { after: ["gate"] }],
  ])("keeps what was changed here %s when they renamed the step and gave its name here to another", (_, mine, got) => {
    const before = structuredClone(JOB);
    const src = { kind: "sql" as const, statements: ["INSERT INTO t SELECT 1"] };
    const prep = { key: "prep", kind: "sql" as const, statements: ["SELECT 0"] };
    const gate = {
      key: "gate",
      kind: "condition" as const,
      expression: "tasks.prep.state == 'succeeded'",
      after: ["prep"],
    };
    before.definition.tasks = [prep, gate, { key: "src", ...src, ...mine }];
    const on = structuredClone(before);
    on.definition.tasks = [prep, gate, { key: "got", ...src, ...got }, { key: "mine", ...src, retries: 4 }];
    const v = jobForm(before);
    Object.assign(v.tasks[2]!, { key: "mine", statements: ["INSERT INTO t SELECT 9"] });
    settleKeys(v);
    const { values, said } = rebased(v, before, on);
    const { tasks } = definitionOf(values);
    expect(tasks.filter((t) => t.statements?.[0]?.endsWith("9"))).toMatchObject([mine]);
    expect(tasks.filter((t) => t.statements?.[0]?.endsWith("1"))).toHaveLength(2);
    expect(said).toContain("no step mine any more");
  });
  it("has a step once that both added alike, when a name is there twice or the names stand in another order", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 1"] },
      { key: "one", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "two", kind: "condition", expression: "tasks.up.state != 'failed'", after: ["up"] },
    ] as typeof before.definition.tasks;
    const on = structuredClone(before);
    on.definition.tasks.push({
      key: "more",
      kind: "sql",
      statements: ["INSERT INTO t SELECT 5"],
      after: ["two", "one", "two"],
      when: { two: true, one: false },
    });
    const v = jobForm(before);
    v.tasks.push({
      ...emptyTask("more"),
      statements: ["INSERT INTO t SELECT 5"],
      after: ["one", "two"],
      when: { one: false, two: true },
    });
    expect(definitionOf(rebase(v, before, on)).tasks.map((t) => t.key)).toEqual(["up", "one", "two", "more"]);
  });
  it("takes the branch they put a step on after a condition named constructor", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 1"] },
      { key: "constructor", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
      { key: "load", kind: "sql", statements: ["SELECT 2"], after: ["constructor"] },
    ] as typeof before.definition.tasks;
    const on = structuredClone(before);
    on.definition.tasks[2]!.when = { constructor: true } as unknown as Record<string, boolean>;
    const v = jobForm(before);
    v.tasks[2]!.retries = "3";
    const load = definitionOf(rebase(v, before, on)).tasks[2];
    expect(load?.retries).toBe(3);
    expect(Object.entries(load?.when ?? {})).toEqual([["constructor", true]]);
  });
  it("does not take two new steps for one that run on a branch there and always here", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "up", kind: "sql", statements: ["SELECT 1"] },
      { key: "ok", kind: "condition", expression: "tasks.up.state == 'succeeded'", after: ["up"] },
    ] as typeof before.definition.tasks;
    const on = structuredClone(before);
    on.definition.tasks.push({
      key: "more",
      kind: "sql",
      statements: ["SELECT 5"],
      after: ["ok"],
      when: { ok: false },
    });
    const v = jobForm(before);
    v.tasks.push({ ...emptyTask("more"), statements: ["SELECT 5"], after: ["ok"] });
    const tasks = definitionOf(rebase(v, before, on)).tasks;
    expect(tasks.find((t) => t.key === "more")?.when).toBeUndefined();
    expect(tasks.find((t) => t.key === "more_2")?.when).toEqual({ ok: false });
  });

  it("gives each of their new steps a name of its own when one here has the name of the first", () => {
    const fresh = theirs((d) => {
      d.tasks = [
        ...d.tasks!,
        { key: "check", kind: "sql", statements: ["SELECT 5"] },
        { key: "check_2", kind: "sql", statements: ["SELECT 6"], after: ["check"] },
        { key: "last", kind: "sql", statements: ["SELECT 7"], after: ["check_2"] },
      ];
    });
    const v = jobForm(JOB);
    v.tasks.push({ ...emptyTask("check"), statements: ["SELECT 1"] });
    const added = rebase(v, JOB, fresh).tasks.filter((t) => /^(check|last)/.test(t.key));
    expect(added.map((t) => [t.key, t.statements[0], t.after]).sort()).toEqual([
      ["check", "SELECT 1", []],
      ["check_2", "SELECT 6", ["check_3"]],
      ["check_3", "SELECT 5", []],
      ["last", "SELECT 7", ["check_2"]],
    ]);
  });

  it("has a step that both added alike once, and names one that differs or that waits for another step", () => {
    const fresh = theirs((d) => {
      d.tasks = [...d.tasks!, { key: "more", kind: "sql", statements: ["SELECT 5"], after: ["extract", "aggregate"] }];
      d.tasks.push({ key: "last", kind: "sql", statements: ["SELECT 7"], after: ["more"] });
    });
    const v = jobForm(JOB);
    v.tasks.push({ ...emptyTask("more"), statements: [" SELECT 5 "], after: ["aggregate", "extract"] });
    const out = rebased(v, JOB, fresh);
    const of = (at: typeof out) => at.values.tasks.slice(2).map((t) => [t.key, t.after]);
    expect(of(out).sort()).toEqual([
      ["last", ["more"]],
      ["more", ["aggregate", "extract"]],
    ]);
    expect(out.said).not.toContain("more");
    const after = ["aggregate", "extract"];
    for (const edit of [{ statements: ["SELECT 6"] }, { statements: ["SELECT 5"], after: ["aggregate"] }]) {
      Object.assign(v.tasks[2]!, edit);
      const two = rebased(v, JOB, fresh);
      expect(
        of(two)
          .map(([key, ups]) => [key, [...ups!].sort()])
          .sort(),
      ).toEqual([
        ["last", ["more_2"]],
        ["more", v.tasks[2]!.after],
        ["more_2", after],
      ]);
      expect(two.said).toContain("You both added a step more. Theirs is more_2 here.");
    }
  });
  it("has a loop kept here beside the one they put back when that one waits for a step on the other branch", () => {
    const as = (...tasks: unknown[]) => {
      const job = structuredClone(JOB);
      job.definition.tasks = tasks as typeof job.definition.tasks;
      return job;
    };
    const top = [
      { key: "src", kind: "sql", statements: ["SELECT 1"], capture_result: true },
      { key: "ok", kind: "condition", expression: "tasks.src.state == 'succeeded'", after: ["src"] },
    ];
    const load = (on: boolean) => ({
      key: "load",
      kind: "sql",
      statements: ["SELECT 2"],
      after: ["ok"],
      when: { ok: on },
    });
    const loop = {
      key: "each",
      kind: "for_each",
      after: ["src", "load"],
      items: { task: "src", value: "days" },
      task: { kind: "sql", statements: ["SELECT :item"] },
    };
    const first = as(...top, load(true), loop);
    const gone = as(...top);
    const v = jobForm(first);
    v.tasks[0]!.key = "mine";
    v.tasks[2]!.retries = "3";
    v.tasks[3]!.timeoutMin = "9";
    settleKeys(v);
    const kept = rebase(v, first, gone);
    const back = (on: boolean) =>
      definitionOf(
        rebase(kept, gone, as(...top, { ...load(on), retries: 3 }, { ...loop, timeout_seconds: 540 })),
      ).tasks.flatMap((t) => (t.kind === "for_each" ? [[t.key, t.after]] : []));
    expect(back(true)).toEqual([["each", ["mine", "load"]]]);
    expect(back(false).sort()).toEqual([
      ["each", ["mine", "load"]],
      ["each_2", ["mine", "load_2"]],
    ]);
  });
  it("does not take two new steps for one that run after different ends of the step before them", () => {
    const fresh = theirs((d) => {
      const more = { key: "more", kind: "sql", statements: ["SELECT 5"], after: ["extract"] } as const;
      d.tasks = [
        ...d.tasks!,
        { ...more, after: [...more.after], statements: [...more.statements], run_if: "any_failed" },
      ];
    });
    const v = jobForm(JOB);
    v.tasks.push({ ...emptyTask("more"), statements: ["SELECT 5"], after: ["extract"] });
    const tasks = definitionOf(rebase(v, JOB, fresh)).tasks;
    expect(tasks.find((t) => t.key === "more")?.run_if).toBeUndefined();
    expect(tasks.find((t) => t.key === "more_2")).toMatchObject({ run_if: "any_failed", after: ["extract"] });
  });
  describe("a condition that reads a step", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "one", kind: "sql", statements: ["SELECT 1"] },
      { key: "two", kind: "sql", statements: ["SELECT 2"] },
      { key: "ok", kind: "condition", expression: "tasks.one.values.x > 1", after: ["one", "two"] },
    ] as typeof before.definition.tasks;
    const swapped = () => {
      const v = jobForm(before);
      v.tasks[0]!.key = "two";
      v.tasks[1]!.key = "one";
      settleKeys(v);
      return v;
    };
    it("reads the same one when two swap their names here, and leaves what is in quotes", () => {
      const v = jobForm(before);
      v.tasks[2]!.expression = `tasks.one.state == 'tasks.one' && "a\\"tasks.two" != tasks . two.values.one`;
      v.tasks[0]!.key = "two";
      v.tasks[1]!.key = "one";
      settleKeys(v);
      expect(v.tasks[2]!.expression).toBe(
        `tasks.two.state == 'tasks.one' && "a\\"tasks.two" != tasks . one.values.one`,
      );
    });
    it("does so too when it is new there, or changed there", () => {
      const on = structuredClone(before);
      on.definition.tasks[2]!.expression = "tasks.one.values.x > 5";
      on.definition.tasks.push({ ...on.definition.tasks[2]!, key: "new", expression: "tasks.two.values.y == 1" });
      const out = rebase(swapped(), before, on).tasks;
      expect(out.map((t) => [t.key, t.expression, t.after])).toEqual([
        ["two", "", []],
        ["one", "", []],
        ["ok", "tasks.two.values.x > 5", ["two", "one"]],
        ["new", "tasks.one.values.y == 1", ["two", "one"]],
      ]);
    });
    it("goes with them when they removed it and only names changed here", () => {
      const on = structuredClone(before);
      on.definition.tasks.pop();
      expect(rebase(swapped(), before, on).tasks.map((t) => t.key)).toEqual(["two", "one"]);
    });
    it("is one step when they renamed it and the one it reads", () => {
      const on = structuredClone(before);
      on.definition.tasks[0]!.key = "first";
      Object.assign(on.definition.tasks[2]!, {
        key: "check",
        expression: "tasks.first.values.x > 1",
        after: ["first", "two"],
      });
      const v = jobForm(before);
      v.tasks[2]!.retries = "3";
      const out = rebase(v, before, on).tasks;
      expect(out.map((t) => [t.key, t.expression, t.retries])).toEqual([
        ["first", "", "0"],
        ["two", "", "0"],
        ["check", "tasks.first.values.x > 1", "3"],
      ]);
    });
    it("is one step when both added it alike, behind a step that was renamed here", () => {
      const was = structuredClone(before);
      was.definition.tasks.pop();
      const v = jobForm(was);
      v.tasks[0]!.key = "first";
      settleKeys(v);
      const ok = { kind: "condition", expression: "tasks.first.values.x > 1", after: ["first", "two"] } as const;
      v.tasks.push({ ...emptyTask("ok"), ...ok, after: [...ok.after] });
      expect(rebase(v, was, before).tasks.map((t) => [t.key, t.expression])).toEqual([
        ["first", ""],
        ["two", ""],
        ["ok", "tasks.first.values.x > 1"],
      ]);
    });
  });
  it("keeps a loop on the step its list comes from, whoever gave that one another name", () => {
    const before = structuredClone(JOB);
    const nested = { kind: "sql", statements: ["SELECT :item"] };
    const loop = (key: string, up: string) =>
      ({ key, kind: "for_each", after: [up], items: { task: up, value: "days" }, task: nested }) as const;
    const load = { key: "load", kind: "sql", statements: ["SELECT 1"] } as const;
    before.definition.tasks = [load, loop("each", "load")] as unknown as typeof before.definition.tasks;
    const names = (v: JobFormValues, on: Job) =>
      patchOf(rebase(v, before, on), before).definition?.tasks.map((t) => [
        t.key,
        t.after,
        (t.items as { task?: string } | undefined)?.task,
      ]);
    const here = jobForm(before);
    here.tasks[0]!.key = "fetch";
    settleKeys(here);
    expect(definitionOf(here).tasks[1]).toMatchObject({ after: ["fetch"], items: { task: "fetch", value: "days" } });
    // Theirs is new and was made behind the step by its old name; it also let more of the loop run at once.
    const on = structuredClone(before);
    Object.assign(on.definition.tasks[1]!, { concurrency: 4 });
    on.definition.tasks.push(loop("too", "load") as unknown as (typeof on.definition.tasks)[number]);
    expect(names(here, on)).toEqual([
      ["fetch", [], undefined],
      ["each", ["fetch"], "fetch"],
      ["too", ["fetch"], "fetch"],
    ]);
    expect(rebase(here, before, on).tasks[1]!.saved?.concurrency).toBe(4);
    // Renamed there.
    const there = structuredClone(before);
    there.definition.tasks = [{ ...load, key: "got" }, loop("loop", "got")] as unknown as typeof on.definition.tasks;
    const v = jobForm(before);
    v.tasks[0]!.retries = "2";
    expect(names(v, there)).toEqual([
      ["got", [], undefined],
      ["loop", ["got"], "got"],
    ]);
  });
  describe("a step they gave another name", () => {
    const before = structuredClone(JOB);
    before.definition.tasks = [
      { key: "a", kind: "sql", statements: ["INSERT INTO t SELECT 1"] },
      { key: "c", kind: "sql", statements: ["SELECT 2"], after: ["a"] },
    ];
    const fresh = (edit: (tasks: typeof before.definition.tasks) => void = () => undefined) => {
      const on = structuredClone(before);
      on.definition.tasks[0]!.key = "b";
      on.definition.tasks[1]!.after = ["b"];
      edit(on.definition.tasks);
      return on;
    };
    const merged = (edit: (v: JobFormValues) => void, on = fresh()) => {
      const v = jobForm(before);
      edit(v);
      settleKeys(v);
      const { values, said } = rebased(v, before, on);
      return { tasks: patchOf(values, before).definition?.tasks, patch: patchOf(values, on), said };
    };

    it.each(["b", "mine"])("is one step when it was renamed here too, to %s", (key) => {
      const { tasks, said } = merged((v) => (v.tasks[0]!.key = key));
      expect(tasks).toMatchObject([
        { key, statements: ["INSERT INTO t SELECT 1"] },
        { key: "c", after: [key] },
      ]);
      expect(tasks).toHaveLength(2);
      expect(said).not.toContain("no step");
    });
    it("is one step when both gave it the same name and changed the same", () => {
      const on = fresh((tasks) => (tasks[0]!.retries = 4));
      const { tasks } = merged((v) => Object.assign(v.tasks[0]!, { key: "b", retries: "4" }), on);
      expect(tasks).toHaveLength(2);
      expect(tasks).toMatchObject([
        { key: "b", retries: 4 },
        { key: "c", after: ["b"] },
      ]);
    });
    it("has their name and what was changed here, and so has what follows it", () => {
      const { tasks } = merged((v) => {
        v.tasks[0]!.statements = ["INSERT INTO t SELECT 9"];
        v.tasks[1]!.retries = "3";
      });
      expect(tasks).toHaveLength(2);
      expect(tasks).toMatchObject([
        { key: "b", statements: ["INSERT INTO t SELECT 9"] },
        { key: "c", after: ["b"], retries: 3 },
      ]);
    });
    it("leaves nothing to save when nothing was changed here", () => {
      expect(merged(() => undefined).patch).toEqual({});
    });
    it("is found with the one behind it renamed too, and when it follows another step by now", () => {
      const on = fresh((tasks) => (tasks[1]!.key = "d"));
      expect(merged((v) => (v.tasks[1]!.retries = "3"), on).tasks).toMatchObject([
        { key: "b" },
        { key: "d", retries: 3 },
      ]);
      const moved = fresh((tasks) => {
        tasks.unshift({ key: "check", kind: "sql", statements: ["SELECT 0"] });
        tasks[1]!.after = ["check"];
      });
      const { tasks } = merged((v) => (v.tasks[0]!.retries = "3"), moved);
      expect(tasks?.map((t) => t.key)).toEqual(["check", "b", "c"]);
      expect(tasks?.[1]).toMatchObject({ after: ["check"], retries: 3 });
    });
    it("has the steps on its branches with it when it is a condition", () => {
      const was = structuredClone(before);
      was.definition.tasks.splice(
        1,
        1,
        { key: "ok", kind: "condition", expression: "tasks.a.state == 'succeeded'", after: ["a"] },
        { key: "c", kind: "sql", statements: ["SELECT 2"], after: ["ok"], when: { ok: true } },
      );
      const on = structuredClone(was);
      on.definition.tasks[1]!.key = "check";
      Object.assign(on.definition.tasks[2]!, { after: ["check"], when: { check: true } });
      const v = jobForm(was);
      expect(patchOf(rebase(v, was, on), on)).toEqual({});
      v.tasks[2]!.retries = "3";
      expect(definitionOf(rebase(v, was, on)).tasks[2]).toMatchObject({
        after: ["check"],
        when: { check: true },
        retries: 3,
      });
    });
    it("stays out when it was removed here", () => {
      expect(merged((v) => removeTask(v, 0)).tasks?.map((t) => t.key)).toEqual(["c"]);
    });
    it("keeps the name from here when another step here has theirs", () => {
      const { tasks } = merged((v) => v.tasks.push({ ...emptyTask("b"), statements: ["SELECT 3"] }));
      expect(tasks).toMatchObject([{ key: "a" }, { key: "c", after: ["a"] }, { key: "b", statements: ["SELECT 3"] }]);
    });
    it("is named beside theirs when they changed it too, as nothing tells that it is the same one", () => {
      const on = fresh((tasks) => (tasks[0]!.statements = ["INSERT INTO t SELECT 5"]));
      const { tasks, said } = merged((v) => (v.tasks[0]!.key = "mine"), on);
      expect(tasks?.map((t) => t.key).sort()).toEqual(["b", "c", "mine"]);
      expect(said).toContain("no step mine any more, but it has a new one: b.");
      // Not changed here: theirs alone.
      const { tasks: theirs, said: plain } = merged(() => undefined, on);
      expect(theirs?.map((t) => t.key)).toEqual(["b", "c"]);
      expect(plain).not.toContain("no step");
    });
  });
});
