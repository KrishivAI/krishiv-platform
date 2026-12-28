- Added: `GET /api/v1/w/{ws}/lineage/graph` and `/lineage/impact` answer the lineage around a table or volume and what
  a change to it may break, filtered to what the caller may see.
- Upgrade: a migration adds `lineage_edges.has_original`; edges stored before the upgrade count as original ones.
