- Internal: once the repository is public, every `cla` run is on a GitHub-hosted runner, so the krishiv-cla app token is
  never minted on the vps2 runner that pull-request builds share (platform 0.1 security review, C-2). While the
  repository is private nothing changes.
