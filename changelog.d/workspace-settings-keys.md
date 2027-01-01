- Removed: the workspace settings `run_code`, `kernel_secrets` and `statement.read_threshold_bytes`. No part of the
  platform reads them, so setting one changed nothing; `GET` and `PUT` now answer `404`, as for any other unknown
  key.
