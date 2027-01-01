- Internal: The sandbox manager can put files into a task's sandbox before its command starts, and keeps the files it
  was asked to keep beside the task's log once the command has ended. No job task type uses it yet.
- Upgrade: Migrations add the columns `results`, `results_kept` and `results_run` to the table `sandboxes` and the column
  `logs_late_at` to the table `runs`. Nothing to do.
