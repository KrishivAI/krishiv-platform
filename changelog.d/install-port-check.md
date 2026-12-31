- Fixed: the installer no longer reports every port as in use on a system without `ss` whose `lsof` is BusyBox's; it
  reads the listening ports from `/proc/net`.
