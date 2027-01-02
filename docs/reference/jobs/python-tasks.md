---
description: "Run a Python file from a volume as a task of a job: what it gets, which Python runs it, and what is not there yet."
---
# Python tasks

A `python` task runs one Python file of a volume in a sandbox of its own. Create it through the API: the console's job
form has no Python task yet.

```json
{
  "key": "load",
  "kind": "python",
  "file": "/Volumes/main/etl/code/load.py"
}
```

## What an admin sets up

- Sandboxes, see [Sandboxes](../sandboxes/index.md). Without them the task fails with `KRISHIV_JOB_SANDBOX_REFUSED`.
- An image with `python3` in it, for the workspace or for the install. The `local` backend uses the Python of the
  machine. The packages your file imports must be in the image.

## What runs

- The file as it was when the job was saved. The save reads the file as you, so it must be there then and you need
  `READ` on its volume. After you change the file, save the job's definition again; until then its runs fail with a
  message that says so.
- Each attempt reads the file when it starts, as the identity the job runs as. That identity needs `READ` on the volume.
- The file is at most 32 MiB. It lies in the sandbox as `main.py`, in the folder the program starts in. Other files next
  to it in the volume are not there.
- The program gets a token of that identity, with its rights, and the platform's addresses. The workspace's
  [network access](../sandboxes/network.md) applies.
- It has 1 CPU, 2 GiB of memory and 10 GiB of disk.
- The run's parameters are in the variable `KRISHIV_JOB_PARAMETERS`, as one JSON object of strings:

```python
import json, os

day = json.loads(os.environ["KRISHIV_JOB_PARAMETERS"])["day"]
```

## Success and logs

Exit code 0 is success. An exception or another exit code fails the attempt. What the program prints is in the task's
log, see [Output of a task](../sandboxes/index.md#output-of-a-task).

## Not there yet

- Files of a Git folder.
- Packages named by the task: put them in the image.
- Secrets and task values: a Python task cannot set a value that a later task reads.
- Python as the nested task of a **For each** task.
