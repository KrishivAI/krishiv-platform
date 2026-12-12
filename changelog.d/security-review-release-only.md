- Internal: the `security-review` check runs only on release pull requests (base `release/*` or the label
  `release`); ordinary pull requests no longer need a per-PR security record. Each release instead passes one deep
  security review of its whole diff before the tag (RELEASING.md "Before a tag").
