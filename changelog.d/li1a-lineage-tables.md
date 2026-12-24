- Upgrade: a migration adds the tables `lineage_events`, `lineage_edges`, `lineage_view_edges` and `lineage_writers`.
  They stay empty until ingest, pipelines or the engine write lineage.
- Internal: the `LineageSink` that ingest, pipelines and refreshes hand their lineage to (LI-1a).
