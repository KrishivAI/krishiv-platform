- Fixed: an install made by `install.sh` starts its default compute and runs queries on it. The `platformd` image
  carries the pinned Krishiv engine, and the compose file sets the authority folder, the compute-internal listener
  and the local compute settings. Before, no compute could start unless those were set by hand.
- Removed: `KRISHIV_COMPUTE_IMAGE` from the compose file; nothing read it.
- Internal: the release's live scan waits for the default compute, installs the sample data and counts a sample table,
  so a release whose install cannot run a query is not signed.
- Removed: `install.sh --form binary` is refused in this release, and a machine without Docker is asked for it. The
  binary form could not start: `platformd` has no `start` command, and nothing set up its database.
- Fixed: the containers of an install can read their secret files on Linux. The files were readable by the installing
  user only, and `platformd` and MinIO run as another user. The folder stays closed to everyone else (mode 0700), and
  `install.sh --reuse` closes it again if it was opened.
- Changed: without control groups, a `local` compute's engine gets 80% of its size's memory as its pool
  (`krishiv.memory.limit`). Before, every compute took 80% of the machine.
- Added: `KRISHIV_COMPUTES_LOCAL_ADVERTISED_HOST=none` gives clients no address for `local` computes. The compose install
  sets it: in 0.1, drivers cannot reach a compute of that install.
- Upgrade: limits of the install `install.sh` makes in 0.1 (`docs/reference/install.md`). Drivers cannot reach a
  compute; computes run as `platformd`'s own user; a size's CPU and memory limits are not enforced; the computes' logs
  grow without a limit; a restart of the `platformd` container ends every compute.
- Added: a compute that failed says why. `GET /computes/{c}` and the list have `last_failure` (`reason`, `message`, `at`)
  while the state is `failed` or `failed_restarting`, with the last lines the engine wrote when it never became ready,
  and `platformd` logs `compute_member_failed`. Before, a failed start was silent.
