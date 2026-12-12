- Added: with `compute.local_users`, a `local` member writes its event file in its own directory
  (`<members>/<member>/events/`, 16 MiB x 2, set by `platformd`; the spec cannot move it) and `platformd` reads it
  only through the launch helper's new `read`, as the member's user: a link or anything but a regular file is
  refused, so nothing of `platformd`'s is read. `LocalBackend::event_segments` and `read_events` are its API. The
  backend now declares `separates_customer_code = true` when both `compute.local_users` and the log writer are set.
