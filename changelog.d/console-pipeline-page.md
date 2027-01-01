- Changed: console, a pipeline's page is one page: how its last run went, the tables it fills as a graph, when it runs
  and its last runs. Its settings stand beside it, with links to its versions, its schedule and its name and storage;
  the workspace's jobs and other pipelines stand at the other side.
- Changed: console, "See your change" in a pipeline's editor opens a page of its own instead of a dialog: the changed
  lines of each file, what happens to each table, and one choice for each table whose rows could be lost. The browser's
  Back leads to the files again.
- Added: a pipeline's versions name the engine's version they were deployed as (`engine_version`), so "See your change"
  compares with the files the engine has, also after a deploy that stopped half-way.
