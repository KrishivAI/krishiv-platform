- Internal: merge queue builds run on GitHub-hosted runners, as pull requests do, and no longer wait for the one vps2
  runner. Pushes to main and nightly runs stay on vps2. The unit tests of platformd's `serve.rs` are in a file of their
  own, so the file is under the 2,000-line cap again with the open pull requests that add to it.
