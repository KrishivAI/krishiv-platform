- Added: `GET /tables/{id}/health` returns a table's health: a score of 0 to 100, its grade and the checks behind it
  (small files, many files, delete files, snapshots, manifests), from the table's last commit and its metadata. A
  number that is not known is shown as unknown, and the table then has no score. The statistics trend has the data
  file and delete file counts too.
- Added: a table's page in the console has a Health tab with the grade, the score and what to do about each reason.
- Upgrade: a migration adds two columns to the `table_commit_stats` table; no action is needed. A table gets its score
  with its next commit.
