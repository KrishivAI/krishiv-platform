- Internal: zero-copy branches (0.2, draft): the branch name rule, the `<workspace>@<branch>/<catalog>` warehouse
  form and the Iceberg routes it serves (namespaces, table list, load, commit), the commit check that
  keeps the snapshots a branch reads, the sweep that discards branches past their time, the housekeeping that
  removes a discarded branch's refs and rows, the one that reads a branch's base snapshots, a daily check that logs
  `branch_ref_check` for a table with the ref of a branch that is gone (or whose metadata it cannot read), and the store tables
  `branches` and `branch_tables`.
- Upgrade: the migration `20261218210000_catalog_branches` adds the empty tables `branches` and `branch_tables`
  and the empty column `commit_log.branch_id`, and `20261218210001_operations_open_branch_discard` a partial index on
  `operations`; `20261218210002_commit_log_work` lets a `commit_log` row name the platform's own work instead of a
  principal, its checks validated by `20261218210003_commit_log_work_validate` while commits go on, and
  `20261218210004_commit_log_branch_idx` builds an index on `commit_log` concurrently; nothing to do.
- Changed: in the commits of a table (`GET .../tables/{id}/commits`), `committed_by` is `null` and the new
  `committed_by_work` is set for a commit of the platform's own work.
- Fixed: a table commit whose snapshot has a sequence number (or, in a v3 table, a first row id) that a commit to another
  ref has used meanwhile is answered `409 CommitFailedException`, which Iceberg clients retry, not `400`.
- Changed: a commit that sets or removes a ref named `krishiv-branch-*` is refused
  (`400 KRISHIV_BRANCH_REF_RESERVED`): the prefix is kept for branches.
- Changed: a new grant of `CREATE` is refused (`400`) on a container where its kind is not created, for example
  `CREATE` of a table on the workspace: such a grant gave nothing. Removing one still works.
