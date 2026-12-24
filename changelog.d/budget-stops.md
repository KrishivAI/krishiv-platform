- Added: a budget for the workspace or a compute can stop running queries when it is used up (`on_exceeded:
  cancel_queries`). It is not a hard limit: queries stop within about 20 minutes, new ones can still start, and data
  loads and jobs are left alone. The budget's status says how many it stopped, and the default stays to alert only.
- Added: a statement that a budget stopped says so in the SQL editor and in the API (`stopped_by_budget`: the budget's
  name and month), and the query's record has the cancel reason `budget`.
- Internal: the housekeeping job that stops the queries of used-up budgets, with its table and columns
  (`budget_stops`, `console_statements.cancel_*`).
