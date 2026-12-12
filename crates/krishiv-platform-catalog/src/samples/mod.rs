// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The sample data (AO1-5): TPC-H at scale 0.1, generated with `tpchgen-cli` as Parquet into the image,
//! installed by the person's click as catalog `samples`, schema `tpch` and eight Iceberg tables. [`tpch`] holds
//! the tables' schemas; a table's first snapshot is written by [`manifest_out`] over the small Avro writer
//! [`avro_out`]; [`bundle`] reads the image's files. The route `samples:install` is [`route`], over the
//! workspace's row [`record`]; [`remove`] drops only what an install made.

pub mod avro_out;
pub mod bundle;
pub mod install;
pub mod manifest_out;
pub mod record;
pub mod remove;
pub mod route;
pub mod sweep;
pub mod tpch;
