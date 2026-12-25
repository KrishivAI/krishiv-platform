// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a backend can enforce.

use std::fmt;
use std::time::Duration;

/// How strongly a sandbox is kept from the machine it runs on. Ordered: a policy names the least it accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Isolation {
    /// No confinement is claimed. Rules the machine does have may still be applied.
    #[default]
    None,
    /// The kernel's own walls around a process (`local-process` with its rules and a user of its own; a container).
    Process,
    /// A user-space kernel (gVisor), checked from inside.
    Gvisor,
    /// A light virtual machine.
    Microvm,
    /// A virtual machine.
    Vm,
}

impl Isolation {
    /// Every class, weakest first.
    pub const ALL: &[Self] = &[
        Self::None,
        Self::Process,
        Self::Gvisor,
        Self::Microvm,
        Self::Vm,
    ];

    /// The class as settings and messages write it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Process => "process",
            Self::Gvisor => "gvisor",
            Self::Microvm => "microvm",
            Self::Vm => "vm",
        }
    }

    /// The class written as `text`, if it is one.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.as_str() == text)
    }
}

impl fmt::Display for Isolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How far a backend enforces a sandbox's outbound network policy. Ordered: each enforces what the one before does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum EgressEnforcement {
    /// Not at all.
    #[default]
    None,
    /// It can cut a sandbox off from every network.
    DenyAll,
    /// It can also let single hosts through, and refuse ranges (the egress proxy).
    Allowlist,
}

impl fmt::Display for EgressEnforcement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::DenyAll => "deny-all",
            Self::Allowlist => "allowlist",
        })
    }
}

/// The two kinds of [`crate::Image`]. A backend runs one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageKind {
    /// The machine's own programs.
    Host,
    /// A pinned container image.
    Pinned,
}

impl fmt::Display for ImageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Host => "the machine's own programs",
            Self::Pinned => "a container image",
        })
    }
}

/// What a backend can do. The default claims nothing, so a capability nobody set is absent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per capability of the spec's list"
)]
pub struct SandboxCaps {
    /// The kind of image it runs; `None`: none.
    pub image: Option<ImageKind>,
    /// The isolation class.
    pub isolation: Isolation,
    /// What keeps the class from being higher, for the person who has to change it ("Linux 6.8 has no Landlock
    /// signal scoping, which needs 6.12"). Shown where a policy refuses the backend for its class.
    pub isolation_limit: Option<String>,
    /// The agent serves the data channel.
    pub data_channel: bool,
    /// A port of the user code can be exposed.
    pub port: bool,
    /// Outbound network enforcement.
    pub egress: EgressEnforcement,
    /// Only the role the spec names reaches the sandbox's listeners, and nothing reaches the user code's own ports.
    pub ingress: bool,
    /// The sandbox's code cannot reach `platformd`'s files, keys and listeners.
    pub separates_customer_code: bool,
    /// Why [`Self::separates_customer_code`] is false, with what restores it, for the person who has to do that.
    pub separation_limit: Option<String>,
    /// The size is enforced.
    pub limits_enforced: bool,
    /// The longest a sandbox may live here; `None` without a bound.
    pub max_lifetime: Option<Duration>,
}
