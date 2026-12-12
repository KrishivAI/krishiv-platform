- Internal: the access decision over what the store read (`krishiv_platform_access::decision::decide`): grants
  flowing down the workspace tree, teams, workspace roles, ownership, the two exceptions to `MANAGE` (`WRITE` in a
  foreign catalog, `RUN CODE`), hidden means absent and the chain `access explain` shows; checked against a slow
  reference on random trees. Not used by `platformd serve` yet.
- Internal: its store read and batch form (`krishiv_platform_access::read::{read, decide_many}`): one statement
  reads the principal, its teams, roles bound to it or its teams, and their grant rows on the given paths.
- Internal: the replica's decision cache (`krishiv_platform_access::cache::Cache`): at most 5 seconds, never for
  `MANAGE`, dropped by the grant and membership outbox events and every entry of a principal on
  `principal.state_changed`.
