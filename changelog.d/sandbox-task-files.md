- Internal: The sandbox manager can put files into a task's sandbox before its command starts, and keeps the files it
  was asked to keep beside the task's log once the command has ended.
- Upgrade: A migration adds the column `results` to the table `sandboxes`. Nothing to do.
