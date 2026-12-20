# Catalog test fixtures

`snapshot_summaries.json`: Iceberg snapshot summaries. `written_by` names the writer of each case. The recorded ones
come from **Spark 4.1.0 + Iceberg 1.12.0** (`iceberg-spark-runtime-4.1_2.13`), because Iceberg 1.12.0 publishes no
runtime for Spark 4.2; the `hand:` ones are written by hand.

A copy-on-write `DELETE` that rewrites a file is recorded as `overwrite`, with the surviving rows as `added-records`.
