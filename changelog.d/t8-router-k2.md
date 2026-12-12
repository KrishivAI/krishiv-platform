- Internal: design note for platform 0.2 topic T8 (router), second PR: compute limits that the engine enforces or the
  API refuses (no limit is stored without being applied), adaptive admission for compute starts and wakes with one
  queue entry per compute, priority classes, deadlines and a fair share per organisation and workspace, idle that
  counts every query as work except a closed list of metadata calls, and the first part of Auto mode for computes
  created at 0.2 (existing computes stay fixed). No behaviour change yet.
