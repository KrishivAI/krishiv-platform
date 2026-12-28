- Added: the job definition knows a `container` task (an image pinned by digest and a command) and checks it, and the
  jobs crate can run one in a sandbox. The server does not run them yet, so a job with one is not saved.
