// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`AdminTrust`]: which of `platformd`'s program certificates a compute member's engine takes.

/// Which program certificates a member's engine takes on its admin service, from the settings it was started with.
/// Later ones are greater; a member started before the manager certificate has none and takes the statements one only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdminTrust {
    /// The statements and the manager certificate: for an engine that caps a user's role at the caller's own.
    Both,
    /// The manager certificate only: for an engine that takes `impersonationRole` and `impersonationDataOnly`.
    Manager,
}

impl AdminTrust {
    /// The recorded word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Manager => "manager",
        }
    }

    /// The trust `word` records; `None` for any other word.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "both" => Some(Self::Both),
            "manager" => Some(Self::Manager),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AdminTrust;

    #[test]
    fn the_admin_trust_reads_back_as_written_and_orders_oldest_first() {
        for trust in [AdminTrust::Both, AdminTrust::Manager] {
            assert_eq!(AdminTrust::parse(trust.as_str()), Some(trust));
        }
        assert_eq!(AdminTrust::parse("statements"), None);
        // A member without a recorded trust is older than any with one.
        assert!(None < Some(AdminTrust::Both));
        assert!(AdminTrust::Both < AdminTrust::Manager);
    }
}
