- Fixed: on a rootless Docker engine, a member whose host port was taken by another program at its start ran without a
  network and stayed `Starting` until the start timed out. The container is now made again and gets new ports.
