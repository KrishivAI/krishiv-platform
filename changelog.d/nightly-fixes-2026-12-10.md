- Internal: each console CI job installs pnpm in its own runner temp folder, so a concurrent job on the same host
  no longer replaces the binary mid-run (exit 127, `pnpm` not found; nightly 2026-12-10).
