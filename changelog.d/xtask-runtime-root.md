- Internal: `cargo xtask` finds the repository root from the directory it runs in, and checks that it was built from
  that checkout's `xtask/` (a hash baked in by `build.rs`): a binary another checkout built into a shared CI target
  folder rebuilds once from this checkout, or refuses, instead of judging the PR by the other branch's rules.
