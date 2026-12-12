---
description: "What a one-machine install starts, where its computes run, and what it does not separate or limit."
---

# What an install starts

`install.sh` needs Docker 24 or later with Docker Compose 2. It starts three containers, in the project `krishiv`:

| Container | What it runs |
|---|---|
| `platformd` | The platform: console and API on `127.0.0.1:8470`, health and metrics on `127.0.0.1:8471` |
| `postgres` | The platform's own database |
| `minio` | An object store. Tables are not in it in 0.1 |

A fourth, `migrate`, runs once before each start and ends.

## Secrets

The installer makes the passwords of the databases and the object store and keeps them in `secrets/` in the install
folder. The containers run as another user, so the files in it can be read by everyone who can enter the folder: the
folder's mode, `0700`, is what keeps the machine's other users out. Do not open it. A copy or a backup of the install
folder holds the same secrets and needs the same care. `install.sh --reuse` closes the folders again if they were
opened.

## Computes

The setup makes one compute, `default`, and starts it. A compute is a `krishiv server` process **inside the
`platformd` container**: the image carries the Krishiv engine this release was tested with, so nothing else is
downloaded and the install needs no access to the Docker socket. Up to ten computes can run at a time. Their ports and
the listener they read the catalogs over are on the container's loopback and are not published.

Tables and the sample data are in the Docker volume `krishiv_krishiv-platformd`, under `lake/`.

## What this form does not do

- **Computes are not separated from the platform.** They run as the same operating system user as `platformd`, in the
  same container. A process of that user can read `platformd`'s keys and the files of every other compute. Run only
  the engine's own SQL on this form, as 0.1 does: it has no Python functions from users.
- **Drivers cannot reach a compute in 0.1.** The computes' ports are not published, so Spark Connect clients such as
  PySpark cannot connect from outside the container, and the console shows no address. Run SQL through the platform.
- **A compute's size is not enforced.** CPU and memory limits of a size need a form with control groups. Here each
  compute plans its queries within 80% of its size's memory and spills beyond that, but nothing stops the process from
  using more. Where the machine or the container has less memory than that, the compute uses 80% of what there is.
  Computes also add up: two that run at once can together need more than the machine has, and the system then ends one
  of the processes. Run only as many as fit. A memory limit on the `platformd` service keeps that inside its container.
- **The computes' logs grow without a limit.** Each writes to files in its folder, under `computes/` in the same volume
  as the tables. They go when the compute's process is replaced or the compute is deleted. Watch the volume's size.
- **Computes stop with `platformd`.** A restart of the container ends every compute and its running queries.
