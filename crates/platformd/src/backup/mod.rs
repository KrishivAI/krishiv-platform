// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install's backups: the worker that takes them ([`worker`]), its rows ([`db`]), how many it keeps (`keep_file`), the dump each one holds
//! ([`dump`]), where they go ([`targets`]), the keys and the kit ([`init`]), a
//! backup made into a database again ([`load`], [`restore`]), the routes ([`routes`]) and the part of the system
//! health ([`health`]).

pub mod db;
pub mod dump;
pub mod files;
pub mod health;
pub mod init;
mod keep_file;
pub mod load;
pub mod pipelines;
pub mod restore;
pub mod routes;
pub mod targets;
pub mod worker;
