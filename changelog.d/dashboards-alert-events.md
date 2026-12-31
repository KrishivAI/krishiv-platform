- Added: an alert that triggers opens an event, which closes when the condition no longer holds, and a second one is open
  while the principal the alert runs as may not run it. `GET /api/v1/w/{ws}/alert-events` lists them, naming the alert
  only to its creator and to who may read the workspace's alerts. Nothing is sent yet.
