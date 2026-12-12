// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `local` backend's two records as JSON: `member.json` ([`MemberFile`]) and `state.json` ([`StateFile`]).

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::files::{ts_field, u16_field, uuid_field};
use super::{KIND, MemberFile, MemberId, StateFile};
use crate::backend::{BackendRef, WriterLost};

impl MemberFile {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "install": self.install.to_string(),
            "member": self.member.0.to_string(),
            "connect_port": self.connect_port,
            "admin_port": self.admin_port,
            "binary": self.binary.to_string_lossy(),
            "args": self.args,
            "memory_bytes": self.limits.map(|l| l.0),
            "cpu_millis": self.limits.map(|l| l.1),
            "run_as": self.run_as,
        })
    }

    pub(super) fn from_json(m: &Map<String, Value>) -> Result<Self, String> {
        let args = m
            .get("args")
            .and_then(Value::as_array)
            .ok_or("args: not a list")?
            .iter()
            .map(|a| a.as_str().map(str::to_owned).ok_or("args: not a string"))
            .collect::<Result<Vec<_>, _>>()?;
        let limits = match (m.get("memory_bytes"), m.get("cpu_millis")) {
            (None | Some(Value::Null), None | Some(Value::Null)) => None,
            (Some(mem), Some(cpu)) => Some((
                mem.as_u64().ok_or("memory_bytes: not a count")?,
                cpu.as_u64()
                    .and_then(|c| u32::try_from(c).ok())
                    .ok_or("cpu_millis: not a count")?,
            )),
            _ => return Err("memory_bytes and cpu_millis: one without the other".into()),
        };
        Ok(Self {
            install: uuid_field(m, "install")?,
            member: MemberId(uuid_field(m, "member")?),
            connect_port: u16_field(m, "connect_port")?,
            admin_port: u16_field(m, "admin_port")?,
            binary: PathBuf::from(m.get("binary").and_then(Value::as_str).ok_or("binary")?),
            args,
            limits,
            run_as: match m.get("run_as") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|u| u32::try_from(u).ok())
                        .ok_or("run_as: not a uid")?,
                ),
            },
        })
    }

    pub(super) fn reference(&self) -> BackendRef {
        let mut m = Map::new();
        m.insert("backend".into(), Value::from(KIND));
        m.insert("member".into(), Value::from(self.member.0.to_string()));
        m.insert("connect_port".into(), Value::from(self.connect_port));
        m.insert("admin_port".into(), Value::from(self.admin_port));
        BackendRef::from_object(m)
    }
}

impl StateFile {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "pid": self.pid,
            "start_ticks": self.start_ticks,
            "started_at": self.started_at.to_string(),
            "ready_at": self.ready_at.map(|t| t.to_string()),
            "finished_at": self.finished_at.map(|t| t.to_string()),
            "code": self.code,
            "writer_pid": self.writer.map(|w| w.0),
            "writer_start_ticks": self.writer.map(|w| w.1),
            "boot_id": self.boot_id,
            "writer_lost": self.writer_lost.is_some(),
            "writer_exit_status": self.writer_lost.and_then(|w| w.exit_status),
        })
    }

    pub(super) fn from_json(m: &Map<String, Value>) -> Result<Self, String> {
        Ok(Self {
            pid: m
                .get("pid")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or("pid")?,
            start_ticks: m
                .get("start_ticks")
                .and_then(Value::as_u64)
                .ok_or("start_ticks")?,
            started_at: ts_field(m, "started_at")?.ok_or("started_at")?,
            ready_at: ts_field(m, "ready_at")?,
            finished_at: ts_field(m, "finished_at")?,
            code: m
                .get("code")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok()),
            // Absent in a file written before the writer existed, or for a member started without one.
            writer: m
                .get("writer_pid")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .zip(m.get("writer_start_ticks").and_then(Value::as_u64)),
            // Absent in a file written before it was kept.
            boot_id: m.get("boot_id").and_then(Value::as_str).map(str::to_owned),
            // Absent in a file written before it was kept: no loss.
            writer_lost: (m.get("writer_lost").and_then(Value::as_bool) == Some(true)).then(|| {
                WriterLost {
                    exit_status: m
                        .get("writer_exit_status")
                        .and_then(Value::as_i64)
                        .and_then(|n| i32::try_from(n).ok()),
                }
            }),
        })
    }
}
