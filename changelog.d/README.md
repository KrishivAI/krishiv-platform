# Changelog fragments

A PR that changes anything under `crates/` or `ui/` adds one file here, `changelog.d/<topic>.md` (the `pr-policy` check).
Cutting a release folds the fragments into `CHANGELOG.md` and removes them; while the repository is private the inert release
workflow only folds them into the dry-run bundle's copy (`RELEASING.md`).

A fragment is one or more lines a user of the release can read, starting with its kind:

```markdown
- Added: `platformd init --print-link` prints the setup link alone on stdout.
```

Kinds: `Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, `Security`. A change nobody outside the repository
notices (a refactor, a test) still adds a fragment that says so: `- Internal: ...`; the release drops those lines.

`Upgrade` is the upgrade notes: what someone upgrading must do or know (a PR with a migration says what it changes
for them); `cargo xtask release-check` fails a release whose migrations changed without one. An entry may go on
over more lines, each indented two spaces. `cargo xtask changelog-fold` builds the release section, one heading per
kind (upgrade notes first, deprecations under their own heading); a fragment it cannot read fails `release-check`.
