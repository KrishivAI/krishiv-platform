- Added: `GET /tables/{id}/health` returns a table's health: a score of 0 to 100, its grade and the checks behind it
  (small files, many files, delete files, snapshots, manifests), from the table's last commit and its metadata. A
  number that is not known is shown as unknown, and the table then has no score. The statistics trend has the data
  file and delete file counts too.
- Added: a table's page in the console has a Health tab with the grade, the score and what to do about each reason.
- Added: `GET` and `PUT` on `/tables/{id}/maintenance` and `/maintenance` read and set the cleanup settings of a table
  and of a workspace: how long snapshots are kept, and whether and when orphan files are deleted. The console has them
  on the Health tab and in the workspace settings. They are only saved so far: no cleanup runs yet.
- Upgrade: migrations add two columns to the `table_commit_stats` table and add the `maintenance_policies` table; no
  action is needed. A table gets its score
  with its next commit.
