// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the proxy is told: which sandboxes are attached and what each may reach.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// The whole wanted state. Each one replaces the one before it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    /// The [`Applied::run`] of the program this is written for. Another run takes nothing from it: what an earlier run
    /// was told may be about addresses that belong to other sandboxes by now.
    pub run: String,
    /// The writer's number for this state, higher than the one before; [`Applied::version`] gives it back.
    pub version: u64,
    /// Ranges (CIDR) no sandbox reaches by a name: the cell's own addresses, the public ones of its hosts included.
    pub closed: Vec<String>,
    /// The attached sandboxes, by sandbox id.
    pub sandboxes: BTreeMap<String, Attachment>,
}

/// One sandbox's network, with the proxy on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    /// The proxy's own address on the sandbox's network.
    pub listen: IpAddr,
    /// The address of the sandbox's own container on that network. Every other caller is dropped, the network's gateway
    /// (which is the host) and containers that join later included.
    pub sandbox: IpAddr,
    /// What the sandbox may reach by HTTP and `CONNECT`.
    pub policy: Policy,
    /// The cell's endpoints the sandbox may use, by the port the proxy takes each on.
    pub forwards: BTreeMap<u16, Forward>,
}

/// What a sandbox may reach outside the cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    /// These hosts and no other.
    Hosts(BTreeSet<Host>),
    /// Every public address but these ranges (CIDR), on the ports of the web.
    OpenMinus(Vec<String>),
}

/// One listed host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// Its exact name, in lower case.
    pub name: String,
    /// The one port it is reached on, over TLS only. Without one: HTTP on 80 and HTTPS on 443.
    pub port: Option<u16>,
}

/// One endpoint of the cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    /// What the log calls it.
    pub name: String,
    /// Where it really is: a name or address the proxy reaches. It is platformd's word, so no rule judges it.
    pub host: String,
    /// The port there.
    pub port: u16,
}

/// What is open, and which [`Wanted`] it comes from. With no sandbox in either list, nothing is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    /// This run of the program: a random word, new at every start.
    pub run: String,
    /// The last [`Wanted::version`] this run took; 0 before the first.
    pub version: u64,
    /// The sandboxes whose ports are all open.
    pub open: BTreeSet<String>,
    /// The sandboxes with no port open, and why. The program tries them again.
    pub failed: BTreeMap<String, String>,
}
