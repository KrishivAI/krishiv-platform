- Internal: design note for platform 0.2 topic T8 (router), second PR: compute limits whose enforcement the API states
  (a new limit the engine cannot enforce yet is refused; a limit stored by 0.1, which had no effect, is announced
  before it applies), adaptive admission for compute starts and wakes with one queue entry per compute, priority
  classes, deadlines and a fair share per organisation and workspace that holds across replicas (entries are locked
  only under the install's admission row, only waiting ones count in the queue bounds, and a request that finds a
  dead entry starts a new turn on it), idle that counts every
  query as work except a closed list of metadata calls, and the first part of Auto mode for computes created at 0.2
  (existing computes stay fixed). No behaviour change yet.
