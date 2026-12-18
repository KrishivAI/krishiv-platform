- Internal: the 11 light PR-gate jobs (changes, machete, text-lint, workflow-lint, semgrep, secrets, osv, pr-policy,
  openapi, generated, gates-ready) of a pull request from a branch of this repository, a push or the merge queue run
  on Celesto CI microVMs (`celesto-memory`); a fork's pull request still runs on a GitHub-hosted runner, and rust, the
  UI, the jobs that read a secret and every nightly job are unchanged. The repository variable `KRISHIV_CELESTO=off`
  sends the light jobs back. The workflow lint accepts a Celesto runner only as the exact `CELESTO_GUARD` value and
  never on a workflow a stranger can start. The setup action installs a pinned, checksummed rustup on a Celesto runner
  without one, and the target-cap test uses tmpfs (/dev/shm) when /tmp is on disk.
