- Added: `platformd serve` serves the console on the public listener (8470): the built files with the console's
  policy header, hashed files cached for a year, every page address answered with the console page, a missing
  hashed file `404` and an unknown `/api/` path the JSON error. A binary built with `--features console` carries
  the build of `ui/apps/console`; `KRISHIV_CONSOLE_DIR` serves a build directory instead (development); a binary
  without either answers with one line naming the build command.
