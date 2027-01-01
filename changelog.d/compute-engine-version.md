- Changed: on a new install, a compute made without an engine setting is set to the minor version of the engine the
  release has, and no longer to `stable`. Existing installs and computes keep `stable`.
- Added: a compute set to an engine version that the release does not have starts on the release's engine and says so
  on its page, in its events and in the API (`engine_fallback`). `platformd upgrade-check` lists these computes.
