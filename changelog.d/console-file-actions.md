- Added: console, file actions on a volume's Files tab: rename or move a file or a folder, delete a file with Undo
  (a volume that keeps no versions asks first), see a file's versions and put an older one back, and restore a file
  deleted earlier by its path. A file that changed since the page was read is not overwritten: the console shows the
  server's reason and reads it again.
- Added: a file's version list says which version is the live file's `current` one, and a move refused because the new
  path is taken names that path in the error's details (`taken`).
