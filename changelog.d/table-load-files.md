- Internal: a table load's source file: one version of a managed volume's file is copied under a private key of the
  volume's store and brought to a scratch folder of the load's own on the managed storage root, where the workspace's
  engine reads it (`krishiv_platform_catalog::volumes::load_copy`), and `platformd serve` removes hourly what ended
  loads left there (`load_sweep`). The storage backends read a byte range of one version of an object. No route starts
  a load yet.
