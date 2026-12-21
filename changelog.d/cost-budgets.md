- Added: a workspace admin sets monthly budgets in core-hours or cost for the workspace, a team, a compute or a cost tag
  (`/api/v1/w/{ws}/budgets`), with thresholds, a forecast and unusual days. `GET .../budgets/{budget}/status` says where one
  stands. A budget stops nothing and sends no message yet: its alerts are in the status.
- Internal: every 5 minutes the server evaluates the budgets and records each new alert once (housekeeping job
  `cost.budget_evaluate`, tables `budgets` and `budget_alerts`).
