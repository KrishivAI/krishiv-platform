// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The sample's tables: TPC-H's eight, with the column types `tpchgen-cli` writes to Parquet (int64 keys, int32
//! small integers, decimal(15,2) money, date32 dates, strings). The files carry no Iceberg field ids, so each
//! table's metadata names them through `schema.name-mapping.default`: the ids below map to the Parquet columns by
//! name.

use serde_json::{Value, json};

/// The schema the sample's tables go in.
pub const SCHEMA: &str = "tpch";

/// The catalog the sample makes in the workspace.
pub const CATALOG: &str = "samples";

/// The label the catalog, the schema and each table carry as their `comment` (no timings are shown beside the
/// data).
pub const LABEL: &str =
    "Sample data generated with tpchgen-cli from the TPC-H schema; not a TPC Benchmark result.";

/// A column type, as Iceberg names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `long` (Parquet int64).
    Long,
    /// `int` (Parquet int32).
    Int,
    /// `decimal(15, 2)`.
    Money,
    /// `date` (Parquet date32).
    Date,
    /// `string`.
    Text,
}

impl Kind {
    fn iceberg(self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Int => "int",
            Self::Money => "decimal(15, 2)",
            Self::Date => "date",
            Self::Text => "string",
        }
    }
}

/// One table of the sample.
#[derive(Debug, Clone, Copy)]
pub struct Table {
    /// Its name, which is also its folder in the bundle.
    pub name: &'static str,
    /// Its columns, in the files' order.
    pub columns: &'static [(&'static str, Kind)],
}

use Kind::{Date, Int, Long, Money, Text};

/// The eight tables, in the order they are installed.
pub const TABLES: &[Table] = &[
    Table {
        name: "region",
        columns: &[("r_regionkey", Long), ("r_name", Text), ("r_comment", Text)],
    },
    Table {
        name: "nation",
        columns: &[
            ("n_nationkey", Long),
            ("n_name", Text),
            ("n_regionkey", Long),
            ("n_comment", Text),
        ],
    },
    Table {
        name: "supplier",
        columns: &[
            ("s_suppkey", Long),
            ("s_name", Text),
            ("s_address", Text),
            ("s_nationkey", Long),
            ("s_phone", Text),
            ("s_acctbal", Money),
            ("s_comment", Text),
        ],
    },
    Table {
        name: "customer",
        columns: &[
            ("c_custkey", Long),
            ("c_name", Text),
            ("c_address", Text),
            ("c_nationkey", Long),
            ("c_phone", Text),
            ("c_acctbal", Money),
            ("c_mktsegment", Text),
            ("c_comment", Text),
        ],
    },
    Table {
        name: "part",
        columns: &[
            ("p_partkey", Long),
            ("p_name", Text),
            ("p_mfgr", Text),
            ("p_brand", Text),
            ("p_type", Text),
            ("p_size", Int),
            ("p_container", Text),
            ("p_retailprice", Money),
            ("p_comment", Text),
        ],
    },
    Table {
        name: "partsupp",
        columns: &[
            ("ps_partkey", Long),
            ("ps_suppkey", Long),
            ("ps_availqty", Int),
            ("ps_supplycost", Money),
            ("ps_comment", Text),
        ],
    },
    Table {
        name: "orders",
        columns: &[
            ("o_orderkey", Long),
            ("o_custkey", Long),
            ("o_orderstatus", Text),
            ("o_totalprice", Money),
            ("o_orderdate", Date),
            ("o_orderpriority", Text),
            ("o_clerk", Text),
            ("o_shippriority", Int),
            ("o_comment", Text),
        ],
    },
    Table {
        name: "lineitem",
        columns: &[
            ("l_orderkey", Long),
            ("l_partkey", Long),
            ("l_suppkey", Long),
            ("l_linenumber", Int),
            ("l_quantity", Money),
            ("l_extendedprice", Money),
            ("l_discount", Money),
            ("l_tax", Money),
            ("l_returnflag", Text),
            ("l_linestatus", Text),
            ("l_shipdate", Date),
            ("l_commitdate", Date),
            ("l_receiptdate", Date),
            ("l_shipinstruct", Text),
            ("l_shipmode", Text),
            ("l_comment", Text),
        ],
    },
];

/// The table named `name`.
#[must_use]
pub fn table(name: &str) -> Option<&'static Table> {
    TABLES.iter().find(|t| t.name == name)
}

impl Table {
    fn ids(&self) -> impl Iterator<Item = (i64, &'static str, Kind)> + '_ {
        (1_i64..)
            .zip(self.columns.iter().map(|(n, k)| (*n, *k)))
            .map(|(id, (n, k))| (id, n, k))
    }

    /// The Iceberg schema (id 0): field ids from 1 in column order, every column optional (Spark reads a Parquet
    /// column as nullable, though `tpchgen-cli` declares every column required).
    #[must_use]
    pub fn schema(&self) -> Value {
        let fields: Vec<Value> = self
            .ids()
            .map(|(id, name, kind)| json!({"id": id, "name": name, "required": false, "type": kind.iceberg()}))
            .collect();
        json!({"type": "struct", "schema-id": 0, "fields": fields})
    }

    /// The highest field id of [`Table::schema`].
    #[must_use]
    pub fn last_column_id(&self) -> i64 {
        i64::try_from(self.columns.len()).unwrap_or(i64::MAX)
    }

    /// `schema.name-mapping.default`: each id to its Parquet column name, as Iceberg's `NameMapping` JSON.
    #[must_use]
    pub fn name_mapping(&self) -> String {
        let fields: Vec<Value> = self
            .ids()
            .map(|(id, name, _)| json!({"field-id": id, "names": [name]}))
            .collect();
        Value::Array(fields).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_tables_with_unique_names_and_the_known_column_counts() {
        let counts: Vec<(&str, usize)> = TABLES.iter().map(|t| (t.name, t.columns.len())).collect();
        assert_eq!(
            counts,
            [
                ("region", 3),
                ("nation", 4),
                ("supplier", 7),
                ("customer", 8),
                ("part", 9),
                ("partsupp", 5),
                ("orders", 9),
                ("lineitem", 16)
            ]
        );
    }

    #[test]
    fn the_schema_numbers_columns_from_one_and_maps_each_by_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let t = table("nation").ok_or("nation")?;
        assert_eq!(
            t.schema(),
            json!({"type": "struct", "schema-id": 0, "fields": [
                {"id": 1, "name": "n_nationkey", "required": false, "type": "long"},
                {"id": 2, "name": "n_name", "required": false, "type": "string"},
                {"id": 3, "name": "n_regionkey", "required": false, "type": "long"},
                {"id": 4, "name": "n_comment", "required": false, "type": "string"},
            ]})
        );
        assert_eq!(t.last_column_id(), 4);
        let mapping: Value = serde_json::from_str(&t.name_mapping())?;
        assert_eq!(mapping[3], json!({"field-id": 4, "names": ["n_comment"]}));
        let money = table("lineitem").ok_or("lineitem")?.schema();
        assert_eq!(money["fields"][5]["type"], "decimal(15, 2)");
        assert_eq!(money["fields"][10]["type"], "date");
        assert!(table("nope").is_none());
        Ok(())
    }
}
