// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's hidden volumes (CT-T5's open part, platform 0.2 T5 DI-1, draft): their
//! `objects` rows live in the workspace's `system` catalog, hidden schema [`WORKSPACE_SCHEMA`], their files at
//! `w/<ws>/v/<volume id>/`. Not listed, not grantable, absent from `SHOW`, the platform API,
//! `:credentials` and the REST surface; each written and read only by the one service named. A workspace gets all
//! four with its default catalogs, and one that lacks some gets them from the backfill ([`crate::defaults`]).

/// The hidden schema of the workspace's `system` catalog that holds them.
pub const WORKSPACE_SCHEMA: &str = "__workspace";

/// A hidden volume of every workspace and the one service that writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HiddenVolume {
    /// The volume's name.
    pub name: &'static str,
    /// The only writer (and reader).
    pub service: &'static str,
    /// Whose storage figure its bytes count in: `true` the workspace's, `false` none (the platform's own logs).
    pub counted: bool,
}

/// The four volumes every workspace gets at creation.
pub const WORKSPACE_VOLUMES: [HiddenVolume; 4] = [
    HiddenVolume {
        name: "__notebook_outputs",
        service: "kernel relay",
        counted: true,
    },
    HiddenVolume {
        name: "__git_repositories",
        service: "git sandboxes",
        counted: true,
    },
    HiddenVolume {
        name: "__shared_results",
        service: "result shares",
        counted: true,
    },
    HiddenVolume {
        name: "__system_logs",
        service: "platform log writer",
        counted: false,
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::RESERVED_PREFIX;

    #[test]
    fn every_hidden_name_is_one_no_user_can_take() {
        assert!(WORKSPACE_SCHEMA.starts_with(RESERVED_PREFIX));
        for volume in WORKSPACE_VOLUMES {
            assert!(volume.name.starts_with(RESERVED_PREFIX), "{volume:?}");
        }
    }

    #[test]
    fn only_the_logs_count_in_no_figure() {
        let uncounted: Vec<_> = WORKSPACE_VOLUMES
            .iter()
            .filter(|v| !v.counted)
            .map(|v| v.name)
            .collect();
        assert_eq!(uncounted, ["__system_logs"]);
    }
}
