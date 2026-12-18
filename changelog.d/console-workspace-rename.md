- Fixed: after a workspace was renamed elsewhere and another one took its old name, an open console tab kept showing and
  changing the first one until it was loaded again.
- Fixed: "Load sample data" says that it could not read how the loading goes, and no longer that the loading failed, when
  only the state of a running install cannot be read.
- Fixed: one engine message larger than 4 MiB made the server forget the messages of all other refused statements.
