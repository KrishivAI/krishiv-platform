<!-- One task per PR, under 10,000 counted changed lines (test code at half weight; lock files and generated files excluded). -->

## Summary

<!-- What and why, in a few lines. Name the issue or task it closes. -->

## Tests run

<!-- The commands you ran and their result lines. -->

```text

```

## Checklist

- [ ] The `cla` status passes ([how to sign](https://github.com/KrishivAI/krishiv-platform/blob/main/CONTRIBUTING.md#contributor-licence-agreement)).
- [ ] Every commit has a human author; no line in a commit or this description names an AI assistant as an author.
- [ ] New source files start with the SPDX and copyright lines (`cargo xtask licence-headers`).
- [ ] Tests come with the change; docs are updated in the same PR; a `changelog.d/` fragment is added for a change under `crates/` or `ui/`.
- [ ] A change under `ui/`: the result of `pnpm test:e2e:container`, or screenshots at every screen size in `ui/README.md`, is above.
- [ ] No `unwrap`, `expect` or `panic` in library code; lint exceptions use `#[expect(lint, reason = "...")]`.
- [ ] A new table carries `org_id` and `workspace_id` under row security, and every query goes through the store's tenancy transaction. PR CI skips the store's `tenancy`, `catalog_check` and `records_denials` tests: when you change `crates/krishiv-platform-store` (migrations, policies) or a table, run `cargo nextest run -p krishiv-platform-store --all-features --locked --profile ci` before marking the pull request ready.
- [ ] A new dependency: why it is needed, its licence is on the allow list (`cargo deny check`), and nothing else already does the job.
