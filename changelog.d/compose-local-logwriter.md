- Fixed: a compute of the install `install.sh` makes keeps its logs within about 32 MiB per process. The `platformd`
  image carries `krishiv-logwriter` and the compose file sets `KRISHIV_COMPUTES_LOCAL_LOG_WRITER`, so each process
  writes to a ring of two 16 MiB files. Before, its `stdout.log` and `stderr.log` grew without a limit on the volume
  that also holds the tables and the keys.
- Changed: the release archives carry `krishiv-logwriter` beside `platformd`.
- Fixed: with `KRISHIV_COMPUTES_LOCAL_LOG_WRITER` set, a compute that fails before it is ready still has the last lines
  it wrote in `last_failure.message`, read from its log ring (stdout and stderr together). Before, it had none.
