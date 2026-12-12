- Changed: every CI job runs on a GitHub-hosted runner; only the signed release jobs use a runner of our own. nextest, uv and cargo-deny are pinned
  downloads, checked by SHA-256.
