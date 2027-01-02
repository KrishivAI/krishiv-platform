- Changed: the release pins the krishiv engine it is tested against: `engine-version.toml` names 0.3.2, the first
  with the read-only sessions that every statement on a compute needs, so `compat.json` lists it in `engine_versions`.
- Changed: a statement sent to the API with the `catalog` or `schema` field is refused on engine 0.3.2; name tables in full
  (`catalog.schema.table`) instead. A later engine release takes `catalog`.
