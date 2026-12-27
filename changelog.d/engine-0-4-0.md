- Changed: the release pins the krishiv engine it is tested against: `engine-version.toml` names 0.4.0, so
  `compat.json` lists it in `engine_versions`. A job's SQL tasks and a statement that writes need it.
- Added: console: Jobs is in the workspace menu, in "+ New" and in the command palette.
- Added: a statement sent to the API with the `catalog` or `schema` field runs there: short table names are looked up in
  that catalog and schema. A compute on an engine before 0.4.0 refuses such a statement; restart it.
