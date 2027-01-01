# Contributing to Krishiv Data Platform

This repository holds Krishiv Data Platform: the server (`platformd`), its modules and the console, around the
[Krishiv Data Engine](https://github.com/KrishivAI/krishiv-engine). It is early work, so expect change. Please read the
[Code of Conduct](CODE_OF_CONDUCT.md) first. **Report security problems as [SECURITY.md](SECURITY.md) describes,
never in a public issue.**

## Before you start

- **Outside contributions are not accepted yet:** the agreement text is not published (see
  [Contributor licence agreement](#contributor-licence-agreement)). Issues are welcome.
- **Small fixes** (a typo, a broken link, a failing test): open a pull request.
- **Anything larger**: open an issue first and say what you want to change, so that nobody's work is wasted on a
  change that does not fit.
- Problems in query results, SQL or Spark compatibility belong to the
  [engine's repository](https://github.com/KrishivAI/krishiv-engine).

## Licences

The platform is licensed under the GNU Affero General Public License, version 3 only ([LICENSE](LICENSE)). Some paths
are Apache-2.0 ([LICENSE-APACHE](LICENSE-APACHE)); [`licensing.toml`](licensing.toml) lists them. The Krishiv
name and logo follow [TRADEMARKS.md](TRADEMARKS.md). Every source file starts with its licence and copyright lines:

```text
// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
```

(`Apache-2.0` in place of `AGPL-3.0-only` under an Apache-2.0 path.) `cargo xtask licence-headers` checks them.

## Set up and build

The toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it on the first build.

```text
git clone https://github.com/KrishivAI/krishiv-platform && cd krishiv-platform
git config core.hooksPath .githooks          # once per clone: the commit and push hooks
cargo build --workspace
cargo xtask doctor                           # what is missing on this machine, with the fix for each
```

The commit hook runs fmt, and clippy for the crates the commit changes only; CI runs the workspace on every pull request.
`KRISHIV_HOOKS_FULL=1` runs clippy on the workspace at commit too.

Maintainers also name their private-terms list, a file outside the repository, once per clone:
`git config krishiv.privateTermsFile <path>`. The push hook then refuses a push whose commits hold a term of it.

The tests use [`cargo-nextest`](https://nexte.st) and a real PostgreSQL 16 with the pgTAP extension; without one they
fail rather than skip. A throwaway container is enough (the tests create their own databases and roles, so the URL
names a superuser). Install pgTAP while building its image, not in a running container: the install can upgrade the
server, and a server upgraded while it runs no longer loads its libraries.

```text
printf 'FROM postgres:16\nRUN apt-get update && apt-get install -y --no-install-recommends postgresql-16-pgtap\n' |
  docker build -t krishiv-platform-postgres -
docker run --rm -d --name krishiv-platform-pg -e POSTGRES_PASSWORD=dev -p 127.0.0.1:5432:5432 krishiv-platform-postgres -c fsync=off -c max_connections=400
until docker exec krishiv-platform-pg pg_isready -U postgres -h 127.0.0.1; do sleep 1; done
export KRISHIV_PLATFORM_TEST_DATABASE_URL=postgres://postgres:dev@127.0.0.1:5432/postgres
cargo nextest run --workspace --all-features --locked --profile ci
```

If port 5432 is taken, publish another port and use it in the URL.

The OIDC sign-in tests also need a Keycloak, and fail without one. To leave them out, add
`-E 'not test(keycloak)'` to the command above. To run them:

```text
docker run --rm -d --name krishiv-platform-keycloak -p 127.0.0.1:8080:8080 -e KC_HOSTNAME=https://keycloak.test \
  -e KC_HTTP_ENABLED=true -e KC_BOOTSTRAP_ADMIN_USERNAME=admin -e KC_BOOTSTRAP_ADMIN_PASSWORD=dev \
  quay.io/keycloak/keycloak:26.8.3 start-dev
export KRISHIV_PLATFORM_TEST_KEYCLOAK_URL=http://127.0.0.1:8080
export KRISHIV_PLATFORM_TEST_KEYCLOAK_PASSWORD=dev
```

CI on a pull request runs clippy (over every target), the unit tests (`--lib --bins`) and the `openapi` test, which fails
when `openapi.json` is stale; the integration tests, the tenant-isolation and row-security ones among them, run in the
merge queue and nightly, in four shards (`.github/workflows/ci.yml`, job `rust-tests`). A release pull request also runs the integration tests, without the slow
database and compute binaries. CI also skips the console's Playwright run (policy, page gates, screenshots) and the rustdoc
build. They run in the merge queue, nightly, and on a ready pull request into `release/*`. The Kubernetes test (the
chart install on kind) runs on a ready pull request that changes the chart or the Kubernetes backend, on every push to
`main` and nightly, not in the merge queue. A failure in the queue takes your pull request out
of the queue, so when you change `ui/`, run `pnpm test:e2e:container` in `ui/apps/console` before you mark it ready, and
when you change public Rust items or their doc comments, run `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace`.
That run loads every page at every screen size we support, from 360 to 5120 px wide, light and dark; put its result in
the pull request ([`ui/README.md`](ui/README.md), "Screen sizes").
Those tests answer the console's calls with stubs. One test has none: the merge queue's `console-on-engine` job sets up a
new install in the browser and runs a query on the pinned engine. To run it here, build the console, have Docker, and use
an engine binary of the version in `engine-version.toml`:

```text
KRISHIV_PLATFORM_TEST_ENGINE=/path/to/krishiv cargo nextest run -p platformd --all-features --run-ignored only \
  -E 'test(=a_new_install_answers_a_query_in_the_browser)'
```

The browser runs in a container on the host's network. A rootless Docker does that only since Docker Engine 29.5: with an
older one the browser cannot reach the platform, and the test fails with a connection error.

When you change `crates/krishiv-platform-store` (migrations, policies) or add or change
a table, run them before you mark the pull request ready:

```text
cargo nextest run -p krishiv-platform-store --all-features --locked --profile ci
```

Builds read the checked-in query data in `.sqlx/`. After you change a `query!`, run `cargo sqlx prepare --workspace`
(`sqlx-cli` 0.9.1) against a migrated database and commit the result.

**When your branch conflicts with main**, run one command from a clean tree:

```text
.github/scripts/sync-main.sh            # or: sync-main.sh <remote>/main
```

It merges main, takes main's side of generated files (`openapi.json`, `Cargo.lock`, the schemas of the console and
the TypeScript SDK and the others), writes them again (the schemas need `pnpm`) and commits the merge with your
sign-off. It stops only on a conflict in a hand-written file: resolve it, `git add`
it and run the script again. Never resolve a generated file by hand.
The console's `openapi.stub.json` and its message files are merged key by key, so two branches that add a key at the
same place do not conflict. `.gitattributes` says which files are merged in which way; a plain `git merge` does not
use it. `sync-main.sh --unattended` is for a job that updates many branches: when hand-written files conflict,
or when the merge would drop an update your branch made only in `Cargo.lock`, it undoes the merge, names the files and
exits with 2. Such a job runs its own copy of the script from `main`, without secrets
in its environment: the generators it starts are the branch's code. Without Node, set `SYNC_MAIN_PNPM` to a command that runs `pnpm` in
a container.
Main's `Cargo.lock` replaces yours: if your branch had updated a dependency in the lock file only, the script ends
with the `cargo update` commands that make the lost updates again. Run them and commit the result.

### Benchmarks

The benchmarks (`benches/` of `krishiv-router`, `krishiv-platform-catalog` and `krishiv-platform-computes`) cover
the CPU work on hot request paths: the router's ClientHello reader and table, the Iceberg manifest reading and name
rules of the catalog, and the conversion of result pages from Arrow to JSON. They use
[divan](https://docs.rs/divan) through CodSpeed's compatibility layer, and need no database. Run them locally with:

```text
cargo bench -p krishiv-router -p krishiv-platform-catalog -p krishiv-platform-computes --features krishiv-platform-computes/bench
```

The `codspeed` workflow (`.github/workflows/codspeed.yml`) measures them with [CodSpeed](https://codspeed.io) on
every push to `main`, and on a ready pull request that changes one of the benchmark crates or has the label `perf`, in
CPU simulation. The CodSpeed check on the pull request reports a benchmark that got slower or faster; add the label when
a change elsewhere may do that. To measure them as CI does, install `cargo-codspeed` and the
[`codspeed` CLI](https://codspeed.io/docs/cli), then:

```text
cargo codspeed build -m simulation -p krishiv-router -p krishiv-platform-catalog -p krishiv-platform-computes --features krishiv-platform-computes/bench
codspeed run -m simulation -- cargo codspeed run
```

## The checks a pull request must pass

CI runs more than this; these are the ones to run before you push:

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo nextest run --workspace --all-features --locked --profile ci
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --locked
cargo deny check                             # licences, banned crates, advisories, sources
cargo xtask precheck                         # layers, lints, file size, licence headers and other repository rules
"$(.github/scripts/ci-tool.sh typos)"        # spelling
"$(.github/scripts/ci-tool.sh taplo)" fmt --check
npx --yes markdownlint-cli2@0.25.0
"$(.github/scripts/ci-tool.sh cargo-machete)"  # unused dependencies
```

The `ci-tool.sh` lines fetch pinned Linux x86_64 releases; on other systems install the same tools
yourself.

- **Layers** (`cargo xtask layering`, `xtask/layers.toml`): a crate depends only on crates in its own or a lower
  layer, and module crates never depend on each other.
- **xtask in a shared target folder:** each CI runner has its own `CARGO_TARGET_DIR` (and xtask its own folder),
  so CI no longer mixes checkouts. Locally, checkouts that share one `CARGO_TARGET_DIR` can still start a binary
  another checkout built: xtask hashes its own `*.rs` sources, `Cargo.toml` and `build.rs` at build time and
  compares that with the checkout it runs in; on a mismatch it rebuilds once from this checkout, and a second
  mismatch (the other checkout rebuilt it in between) fails with "run the command again": rerun it.
- **File size** (`cargo xtask file-size`): no Rust source file grows past 2,000 lines.
- **Lints**: no `unwrap`, `expect` or `panic` in library code; no `unsafe` (the workspace lint
  `unsafe_code = "forbid"` in `Cargo.toml`); a lint exception is `#[expect(lint, reason = "...")]`, never `#[allow]`.
- **Tenancy**: every table that is not on the install-wide list is under forced row security and carries `org_id`
  (`organizations` its `id`), a workspace's table `workspace_id` too; queries go through the store's tenancy
  transaction.
- **Dependencies** go in `[workspace.dependencies]` with `default-features = false`, under a licence on the allow
  list. A new dependency needs a reason in the pull request: what it does that our code or an existing dependency
  does not.
- **Commit authors** are people. A commit or pull request description that names an AI assistant as a co-author
  fails the attribution check; use your tools as you like, but you are the author.

## Pull requests

- One change per pull request. CI prints its size (counted changed lines: test code at half weight; lock files and
  generated files are not counted) and nothing fails on it, but a smaller change is reviewed faster.
- Open the pull request as a draft while you work: on a draft CI runs only the fast checks (fmt, lints, secrets,
  private terms, PR policy, and the UI's lints, types and unit tests when `ui/` changed) and its `gates-ready` stays red.
  The whole gate, and the benchmarks and the gVisor sandbox tests when your change touches them, run when you mark it
  ready for review and on every push after that. A workflow you add for pull requests follows the same rule.
- Editing the title or body, or changing a label, runs only the `pr-policy` workflow again. When it was red and is now
  green, re-run the failed jobs of the last `ci` run (`gh run rerun <run id> --failed`), so that `gates-ready` reads the new
  result. The merge queue reads it once more: a pull request whose `pr-policy` is red at that point does not merge.
- Tests come with the change, and docs are updated in the same pull request.
- A new migration (`crates/krishiv-platform-store/migrations/`) has a version later than the newest on `main`, a version no
  other migration has, and starts with `SET lock_timeout = '5s';` (a `-- no-transaction` file for `CREATE INDEX
  CONCURRENTLY` is the exception). `cargo xtask migrations --base origin/main` checks it; a migration already on `main`
  never changes (`frozen-migrations`).
- A change under `crates/` or `ui/` adds a changelog fragment ([`changelog.d/`](changelog.d/README.md)); do not edit
  `CHANGELOG.md`.
- Fill in the pull request template: what and why, and the commands you ran with their results.
- Maintainers' branches are named `p<phase>/<task>-<slug>` or `pf<phase>/<task>-<slug>`; a branch on your fork can
  have any name.
- Every pull request is reviewed before it is merged, and merged by squash.
- A release pull request that changes some paths needs an extra review: see
  [Security-sensitive paths](#security-sensitive-paths). An ordinary pull request does not.

## Reporting bugs and asking for features

Use the issue forms: **Bug report** or **Feature request**. Never paste passwords, keys, tokens or connection
strings into an issue; replace them with `<redacted>`.

## Contributor licence agreement

Every PR needs the commit status `cla`. It passes when the person who opened the PR, and every author, committer and
`Co-authored-by` of its commits, has signed the Krishiv Contributor License Agreement with Krishiv AI, the party that
receives the rights it grants (or, while the repository is
private, is on `cla/allow-list.txt` and opened the PR themselves).

- **Sign:** comment on your PR with exactly this line, and nothing else in the comment:

  ```text
  I have read the Krishiv Contributor License Agreement and I sign it.
  ```

  The check compares the whole comment, so a quote, a second line or a changed word does not count.
- **Check again:** comment `recheck cla` (for example after a co-author has signed).
- **The agreement text:** being written with the project's lawyer; it is linked here before the repository is
  public. Until then outside contributions are not accepted.
- **A company:** a corporate CLA covers the GitHub accounts the company names; contact the maintainers to set one
  up.
- Commits whose author, committer or co-author email belongs to no GitHub account cannot be matched to a signature:
  use the address of your GitHub account, or its `users.noreply.github.com` address. A `Co-authored-by` trailer
  needs the noreply form with the account id, `<id>+<login>@users.noreply.github.com` (the older
  `<login>@users.noreply.github.com` carries no id and cannot be matched).
- Signatures belong to the GitHub account id, not the login: renaming your account keeps your signature, and a
  login someone else gives up does not carry theirs.
- A PR with more than 250 commits cannot be checked: squash or split it.

## Security-sensitive paths

`.github/security-paths` lists the paths whose change needs a deeper review: the check's own machinery (`xtask/`,
the Cargo manifests and lock file, `.cargo/`, the toolchain file, build scripts), CI and release workflows and the
policy files, sign-in and identity, access and grants, tenancy, secrets, keys and crypto, migrations, sandboxes,
egress, and parsers of outside input, in crates and in the console (with the console's server files, its
package manifests and lock files and `svelte.config.*`), and the agents' `.claude/settings.json`.

**Ordinary pull requests need no per-PR security record**: the `security-review` job is skipped
and `gates-ready` does not ask for it; their review is the normal one. The list scopes two things instead:

- **The release security review:** before each release tag, one deep security review of the whole release diff
  (the previous tag to the release head) with these paths as its focus; the release waits for its findings
  ([RELEASING.md "Before a tag"](RELEASING.md#before-a-tag-owner)).
- **Release pull requests:** a pull request into a `release/*` branch, or one with the label `release`, that adds,
  edits, deletes or moves any of them passes `gates-ready` only when the newest review record (Fable or
  Opus) of its **current head** on the PR is a pass, as below. A label or base branch
  changed on a ready pull request does not start that check by itself: convert the pull request to draft and back to
  ready. The merge queue refuses a pull request that has the label `release` without a passed `security-review`.

- **The record:** a PR comment or review, by someone with **write, maintain or admin permission** on the
  repository (read for each author from the API at every run), with these two lines, the commit written as the
  **full 40-character SHA** (a short SHA could be matched by a later commit made to look alike):

  ```text
  Reviewed-by: Opus
  Diff review passed at <full head sha>
  ```

  The first line may be `Reviewed-by: Fable` instead, alone on its line. The second line is the whole line (`Diff
  review passed (<full head sha>)` is accepted too). The full review stays in the internal review file; the comment
  carries its verdict. A new push needs a new record, with one exception:
- **Carry-over across a clean merge of the base:** a pass of an earlier commit R also covers the head when the head is
  only merges of the base branch away from R: each commit from R to the head (first parents) is a two-parent merge
  whose second parent is on the base, git resolved each one alone (`git show --remerge-diff` is empty, so no conflict
  fixed by hand and no edit folded into the merge), and R and the head carry the same patch against the base (`git
  patch-id --stable` of the diffs without context lines). Any other commit needs a new record. A record of the head,
  or of any merge since R, whose newest verdict is not a pass stops the carry: a re-check that requested changes is
  never overridden by an older pass, not even after one more merge. A record that passes the head itself decides alone
  (`xtask/src/review_carry.rs`, `security_review::carry`).
- **A later verdict wins:** any record of such an author that has a line starting `Reviewed-by: Opus` or
  `Reviewed-by: Fable` and names the head is a review record of it; the newest one decides, whichever reviewer
  wrote it. So a re-check that posts `Reviewed-by: Opus (changes requested)` with the head SHA revokes an earlier
  pass of that head.
- **Rerun:** a comment does not start the checks, so after posting it rerun the failed jobs of the PR's last `ci`
  run (`gh run rerun <run id> --failed`); `security-review` and `gates-ready` run again.
- **The list:** the check reads `.github/security-paths` and its own code from the PR's base branch, so a PR
  cannot loosen the list or the matcher for itself; a change to either is itself security-sensitive. Patterns are
  repository-relative globs (`**` any folders, `*` within one name, a folder pattern covers everything under it,
  ASCII case ignored), broad on purpose. When code lands in a new sensitive area, its PR adds the pattern.
- **What the check cannot guard:** a `pull_request` run takes `.github/workflows/ci.yml` from the PR itself, so a
  PR that edits the workflow can change or drop the job for itself. The backstop is the code owner's review of
  `/.github/` (`.github/CODEOWNERS`), which holds only once the `main` ruleset requires code-owner review. And the job
  runs on a self-hosted runner, where other jobs run PR code as the same user, so its verdict is only as trustworthy as
  that runner until the job moves to a GitHub-hosted one. The same holds for `private-terms` and the weekly
  `history-terms`, which run on that runner with the `PRIVATE_TERMS` secret while the private repository has no Actions
  budget; a fork's pull request still runs on a GitHub-hosted runner without it.
- **Locally:** `cargo xtask security-review --paths .github/security-paths --changed <file of paths> --head <sha>
  --evidence <JSON lines of {body, user, permission, at}>`.

## Commit identities

While outside contributions are not accepted, every author, committer, `Signed-off-by` and `Co-authored-by` of a
commit is exactly one of the pairs in `.github/commit-identities`, name and email together (GitHub's own web-flow
identity is allowed as committer only). The commit-msg hook refuses any other identity before the commit exists, the
pre-push hook checks the pushed commits no remote has yet (a commit made with `--no-verify` included), and CI's
`pr-policy` checks every commit of the PR again. Set `user.name` and `user.email` together (`git config --worktree` for both),
never one alone: `git -c user.name=...`, `--author` or `GIT_AUTHOR_NAME` on its own pairs one person's name with the
other's email. A commit already pushed with a wrong pair is listed there as `exempt` (history is not rewritten).
The rule changes before the repository is public, so that outside contributors can open PRs.
