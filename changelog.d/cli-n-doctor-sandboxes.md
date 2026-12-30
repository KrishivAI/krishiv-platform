- Added: with `docker` sandboxes, `platformd doctor` also checks the sandbox host: the Docker Engine, gVisor, the
  disk limit, the ports closed to sandboxes and the wall around this machine. It needs `platformd init` to have run,
  and starts containers that it removes again.
