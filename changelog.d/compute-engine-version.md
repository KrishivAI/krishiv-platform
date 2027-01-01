- Changed: creating or changing a compute refuses an engine version the install does not have, with
  `KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED`. `stable`, the installed version and its minor line (such as `0.3`) are
  taken; `lts`, `preview` and any other version are not.
- Upgrade: the engine version in the install's settings (`KRISHIV_COMPUTES_LOCAL_ENGINE_VERSION` or its Kubernetes
  equivalent) must be `MAJOR.MINOR.PATCH`, with an optional pre-release; otherwise `platformd` does not start.
