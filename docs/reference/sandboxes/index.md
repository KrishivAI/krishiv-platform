---
description: "Sandboxes in the Krishiv Platform: what they are, the profiles, the isolation classes, the backends, and how to turn on local-process sandboxes."
---

# Sandboxes and backends

> **Draft.** `platformd` can run the sandbox manager and serves the routes below. Nothing asks for a sandbox yet:
> the notebook kernels and job tasks that will are not on `main`.

A sandbox is where the platform runs code that a person or a service principal wrote. A workspace never makes one
directly: the feature that needs one does, and the platform ends it.

## Profiles

| Profile | For | Ends |
|---|---|---|
| `session` | A notebook's kernel. | After the idle limit (1 hour by default, `sandbox.idle_limits`), or when stopped. |
| `task` | One attempt of a job task. | When its command ends. |

## Isolation classes

From weakest to strongest: `none`, `process`, `gvisor`, `microvm`, `vm`. A backend declares the class it gives.
A workspace's `sandbox.min_isolation` setting can raise the least class its sandboxes may have; a sandbox that no
backend can give that class is refused, not run with a weaker one.

## Backends

| Backend | State | What it separates |
|---|---|---|
| `local-process` | `platformd` runs it, for an install of one person. | Nothing is promised: class `none`. User code runs as `platformd`'s own user. |
| `docker` | Built, but `platformd` cannot be configured to use it yet. | One container and one network per sandbox; gVisor where the engine has it. Linux engines with root only; not Docker Desktop. |

Kubernetes backends are not built.

## `local-process`

Use it only when one person uses the install: nothing keeps one person's sandbox from another's. The kernel's
Landlock and a system call filter are applied as far as the kernel has them, which is not a promise. A sandbox can
see the names and command lines of the person's other programs, and two processes started by separate commands in
one sandbox cannot signal each other.

Set these on `platformd`. Once `…_AGENT` is set, the next five are required too.

| Variable | Value |
|---|---|
| `KRISHIV_SANDBOXES_LOCAL_AGENT` | The path of `krishiv-sandboxd`. Unset: no sandbox manager runs. |
| `KRISHIV_SANDBOXES_LOCAL_HELPER` | The path of `krishiv-sandbox-files`. |
| `KRISHIV_SANDBOXES_LOCAL_LOG_WRITER` | The path of `krishiv-logwriter`. |
| `KRISHIV_SANDBOXES_LOCAL_ROOT` | The directory of the sandboxes: an absolute, short path, used by one `platformd` at a time. |
| `KRISHIV_SANDBOXES_SINGLE_PERSON` | `true`. Anything else stops `platformd` from starting with these sandboxes. |
| `KRISHIV_SANDBOXES_LOCAL_CONNECT_PORT` | The loopback port of Spark Connect. |
| `KRISHIV_SANDBOXES_LOCAL_FLIGHT_SQL_PORT` | Optional. The loopback port of Flight SQL. |
| `KRISHIV_SANDBOXES_LOCAL_CGROUP` | Optional. A cgroup v2 directory delegated to `platformd`. |
| `KRISHIV_SANDBOXES_LOCAL_RUNTIMES` | Optional. More paths user code may read and run, separated by `:`, such as a Python outside `/usr`. |

The manager starts after `init` has recorded the install, without a restart.

**Limits.** With `…_CGROUP`, CPU, memory and process limits are enforced. Without it they are not, and code that
hides from the platform can be left running after its sandbox counts as destroyed. Nothing limits disk use.

**Restarts.** A sandbox keeps running while `platformd` is down, and a new `platformd` on the same root takes it
up again.

## See and stop sandboxes

| Route | |
|---|---|
| `GET /api/v1/w/{ws}/sandboxes` | Newest first. Filters: `profile`, `owner`, `state`. |
| `GET /api/v1/w/{ws}/sandboxes/{sandbox}` | One sandbox. |
| `POST /api/v1/w/{ws}/sandboxes/{sandbox}:stop` | Ends its code and deletes its files. |

A person sees and stops the sandboxes whose code runs with their own rights. Who manages the workspace sees and
stops all of them. To anybody else a sandbox does not exist.
