// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The choice of a backend: the first configured one that has everything the policy and the profile need. There is
//! no second best: when none has it, the request is refused and the answer names what each one lacks.

use std::fmt;
use std::time::Duration;

use crate::caps::{EgressEnforcement, ImageKind, Isolation, SandboxCaps};
use crate::spec::{Egress, Profile};

/// Whether one person or several use the install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstallKind {
    /// One person's own install: there is nobody to keep apart, so network enforcement is not required.
    SinglePerson,
    /// Anything else.
    MultiPerson,
}

/// What an install accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    install: InstallKind,
    min_isolation: Option<Isolation>,
}

impl Policy {
    /// The weakest class an install of several people may use, whatever its setting says.
    pub const MULTI_PERSON_FLOOR: Isolation = Isolation::Gvisor;

    /// The policy of an install with the setting `sandbox.min_isolation`, or without one.
    #[must_use]
    pub const fn new(install: InstallKind, min_isolation: Option<Isolation>) -> Self {
        Self {
            install,
            min_isolation,
        }
    }

    /// This policy with a workspace's own least class on top: it can raise the install's, never lower it.
    #[must_use]
    pub fn raised(self, workspace: Option<Isolation>) -> Self {
        Self {
            min_isolation: self.min_isolation.max(workspace),
            ..self
        }
    }

    /// The least class accepted. Without a setting: `none` on a single-person install,
    /// [`Self::MULTI_PERSON_FLOOR`] on any other. A setting can raise the floor, never lower it.
    #[must_use]
    pub fn least_isolation(&self) -> Isolation {
        let floor = match self.install {
            InstallKind::SinglePerson => Isolation::None,
            InstallKind::MultiPerson => Self::MULTI_PERSON_FLOOR,
        };
        self.min_isolation.map_or(floor, |set| set.max(floor))
    }
}

/// What one sandbox asks of a backend.
#[derive(Debug, Clone, Copy)]
pub struct Need<'a> {
    /// Its profile.
    pub profile: Profile,
    /// The kind of the image the request names. `None` when it names none: it then gets the chosen backend's own
    /// default.
    pub image: Option<ImageKind>,
    /// Its outbound network policy.
    pub egress: &'a Egress,
    /// How long it may live at most.
    pub lifetime: Duration,
    /// Whether the manager moves files of this task, over its data channel ([`SandboxSpec::manager_files`]).
    ///
    /// [`SandboxSpec::manager_files`]: crate::SandboxSpec::manager_files
    pub manager_files: bool,
}

/// A configured backend and what it declared.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    /// Its kind.
    pub kind: &'a str,
    /// Its capabilities, as it declared them last.
    pub caps: &'a SandboxCaps,
}

/// One thing a backend lacks. Its text is for an admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// It does not run this kind of image. A backend that runs the machine's own programs must never take a request
    /// for an image: it would run something else than was asked for.
    Image(ImageKind),
    /// The isolation class.
    Isolation {
        /// The least class accepted.
        least: Isolation,
        /// The backend's.
        offered: Isolation,
        /// What keeps it from being higher ([`SandboxCaps::isolation_limit`]).
        limit: Option<String>,
    },
    /// The data channel.
    DataChannel,
    /// An exposed port.
    Port,
    /// Outbound network enforcement.
    Egress {
        /// What the sandbox's policy needs.
        needed: EgressEnforcement,
        /// The backend's.
        offered: EgressEnforcement,
    },
    /// Inbound network enforcement.
    Ingress,
    /// The wall between the sandbox's code and `platformd`.
    Separation,
    /// Enforced sizes.
    Limits,
    /// A long enough life.
    Lifetime {
        /// What the sandbox asks for.
        needed: Duration,
        /// The backend's bound.
        offered: Duration,
    },
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Image(asked) => write!(f, "it does not run {asked}"),
            Self::Isolation {
                least,
                offered,
                limit,
            } => {
                write!(f, "isolation is {offered}, at least {least} is required")?;
                limit.as_ref().map_or(Ok(()), |l| write!(f, " ({l})"))
            }
            Self::DataChannel => f.write_str("no data channel"),
            Self::Port => f.write_str("no exposed port"),
            Self::Egress { needed, offered } => {
                write!(f, "egress enforcement is {offered}, {needed} is required")
            }
            Self::Ingress => f.write_str("ingress is not enforced"),
            Self::Separation => f.write_str("sandbox code is not separated from platformd"),
            Self::Limits => f.write_str("size limits are not enforced"),
            Self::Lifetime { needed, offered } => write!(
                f,
                "a sandbox lives at most {} s here, {} s is required",
                offered.as_secs(),
                needed.as_secs()
            ),
        }
    }
}

/// A backend that was not chosen, and everything it lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    /// Its kind.
    pub kind: String,
    /// What it lacks; never empty.
    pub missing: Vec<Missing>,
}

/// No configured backend has what the sandbox needs (`KRISHIV_SANDBOX_NO_BACKEND`). Nothing changes until an admin
/// acts, so it is not retried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoBackend {
    /// Every configured backend, in the admin's order. Empty when none is configured.
    pub rejected: Vec<Rejected>,
}

impl fmt::Display for NoBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.rejected.is_empty() {
            return f.write_str("no sandbox backend is configured");
        }
        f.write_str("no configured sandbox backend can run this")?;
        for backend in &self.rejected {
            write!(f, "; {}: ", backend.kind)?;
            for (i, missing) in backend.missing.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{missing}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for NoBackend {}

/// The first of `backends` (the admin's order) that has everything `need` and `policy` ask for, as its place in the
/// list.
///
/// # Errors
/// [`NoBackend`] when none has.
pub fn choose(
    policy: &Policy,
    need: &Need<'_>,
    backends: &[Candidate<'_>],
) -> Result<usize, NoBackend> {
    let mut rejected = Vec::with_capacity(backends.len());
    for (place, backend) in backends.iter().enumerate() {
        let missing = missing(policy, need, backend.caps);
        if missing.is_empty() {
            return Ok(place);
        }
        rejected.push(Rejected {
            kind: backend.kind.to_owned(),
            missing,
        });
    }
    Err(NoBackend { rejected })
}

/// Everything `caps` lacks.
fn missing(policy: &Policy, need: &Need<'_>, caps: &SandboxCaps) -> Vec<Missing> {
    let mut missing = Vec::new();
    if let Some(asked) = need.image
        && caps.image != Some(asked)
    {
        missing.push(Missing::Image(asked));
    }
    let least = policy.least_isolation();
    if caps.isolation < least {
        missing.push(Missing::Isolation {
            least,
            offered: caps.isolation,
            limit: caps.isolation_limit.clone(),
        });
    }
    // A session is used over its data channel and its kernel's port. Nobody reaches a task but the manager, over the data
    // channel, when it has files.
    let reached = match need.profile {
        Profile::Session => true,
        Profile::Task => false,
    };
    if (reached || need.manager_files) && !caps.data_channel {
        missing.push(Missing::DataChannel);
    }
    if reached && !caps.port {
        missing.push(Missing::Port);
    }
    if let Some(offered) = caps.max_lifetime
        && offered < need.lifetime
    {
        missing.push(Missing::Lifetime {
            needed: need.lifetime,
            offered,
        });
    }
    if policy.install == InstallKind::SinglePerson {
        return missing;
    }
    let needed = need.egress.enforcement();
    if caps.egress < needed {
        missing.push(Missing::Egress {
            needed,
            offered: caps.egress,
        });
    }
    if reached && !caps.ingress {
        missing.push(Missing::Ingress);
    }
    if !caps.separates_customer_code {
        missing.push(Missing::Separation);
    }
    if !caps.limits_enforced {
        missing.push(Missing::Limits);
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    /// A backend that has everything, in class `isolation`.
    fn full(isolation: Isolation) -> SandboxCaps {
        SandboxCaps {
            image: Some(ImageKind::Pinned),
            isolation,
            isolation_limit: None,
            data_channel: true,
            port: true,
            egress: EgressEnforcement::Allowlist,
            ingress: true,
            separates_customer_code: true,
            separation_limit: None,
            limits_enforced: true,
            max_lifetime: None,
        }
    }

    /// `local-process` on a person's machine: usable, and it enforces nothing it cannot.
    fn local(isolation: Isolation) -> SandboxCaps {
        SandboxCaps {
            image: Some(ImageKind::Host),
            isolation,
            data_channel: true,
            port: true,
            ..SandboxCaps::default()
        }
    }

    fn pick(
        policy: Policy,
        profile: Profile,
        egress: &Egress,
        backends: &[(&str, SandboxCaps)],
    ) -> Result<usize, NoBackend> {
        let candidates: Vec<_> = backends
            .iter()
            .map(|(kind, caps)| Candidate { kind, caps })
            .collect();
        let need = Need {
            profile,
            image: None,
            egress,
            lifetime: DAY,
            manager_files: false,
        };
        choose(&policy, &need, &candidates)
    }

    fn hosts() -> Egress {
        Egress::Allowlist([crate::AllowedHost::web("pypi.org")].into())
    }

    #[test]
    fn an_image_never_goes_to_a_backend_that_runs_something_else() -> Result<(), NoBackend> {
        let (host, docker) = (local(Isolation::Process), full(Isolation::Gvisor));
        let both = [
            Candidate {
                kind: "local-process",
                caps: &host,
            },
            Candidate {
                kind: "docker",
                caps: &docker,
            },
        ];
        let policy = Policy::new(InstallKind::SinglePerson, None);
        let need = |image| Need {
            profile: Profile::Task,
            image,
            egress: &Egress::DenyAll,
            lifetime: DAY,
            manager_files: false,
        };
        assert_eq!(choose(&policy, &need(None), &both)?, 0);
        assert_eq!(choose(&policy, &need(Some(ImageKind::Host)), &both)?, 0);
        assert_eq!(choose(&policy, &need(Some(ImageKind::Pinned)), &both)?, 1);
        let refused = choose(&policy, &need(Some(ImageKind::Pinned)), &both[..1]);
        assert_eq!(
            refused.map_err(|e| e.to_string()),
            Err("no configured sandbox backend can run this; local-process: it does not run a container image".into())
        );
        // A backend that declared nothing runs nothing that is named.
        let silent = [Candidate {
            kind: "x",
            caps: &SandboxCaps::default(),
        }];
        assert!(choose(&policy, &need(Some(ImageKind::Host)), &silent).is_err());
        Ok(())
    }

    #[test]
    fn a_workspace_raises_the_least_class_and_never_lowers_it() {
        for install in [InstallKind::SinglePerson, InstallKind::MultiPerson] {
            let sets = || std::iter::once(None).chain(Isolation::ALL.iter().copied().map(Some));
            for set in sets() {
                let policy = Policy::new(install, set);
                assert_eq!(policy.raised(None), policy);
                for own in sets() {
                    let raised = policy.raised(own).least_isolation();
                    let wanted = own.unwrap_or(Isolation::None);
                    assert_eq!(raised, policy.least_isolation().max(wanted));
                }
            }
        }
    }

    #[test]
    fn every_policy_profile_and_class_is_accepted_only_at_or_above_the_floor() {
        for install in [InstallKind::SinglePerson, InstallKind::MultiPerson] {
            for set in [None]
                .into_iter()
                .chain(Isolation::ALL.iter().copied().map(Some))
            {
                let policy = Policy::new(install, set);
                // Written out, not taken from `least_isolation`, which is under test.
                let floor = match (install, set) {
                    (InstallKind::SinglePerson, None) => Isolation::None,
                    (InstallKind::SinglePerson, Some(set)) => set,
                    (
                        InstallKind::MultiPerson,
                        Some(set @ (Isolation::Microvm | Isolation::Vm)),
                    ) => set,
                    (InstallKind::MultiPerson, _) => Isolation::Gvisor,
                };
                for profile in Profile::ALL {
                    for &class in Isolation::ALL {
                        let got = pick(policy, *profile, &hosts(), &[("b", full(class))]);
                        assert_eq!(
                            got.is_ok(),
                            class >= floor,
                            "{install:?} {set:?} {profile:?} {class}: {got:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn one_person_uses_local_process_without_enforcement_and_several_never_do() {
        let backends = [("local-process", local(Isolation::None))];
        for profile in Profile::ALL {
            let one = Policy::new(InstallKind::SinglePerson, None);
            assert_eq!(pick(one, *profile, &hosts(), &backends), Ok(0));
            // Not even with the setting at its weakest.
            let several = Policy::new(InstallKind::MultiPerson, Some(Isolation::None));
            assert!(pick(several, *profile, &hosts(), &backends).is_err());
        }
    }

    #[test]
    fn a_kernel_below_the_floor_is_refused_by_name_where_process_is_required() {
        let mut caps = local(Isolation::None);
        caps.isolation_limit =
            Some("Linux 6.8 has no Landlock signal scoping, which needs Linux 6.12".into());
        let policy = Policy::new(InstallKind::SinglePerson, Some(Isolation::Process));
        let refused = pick(
            policy,
            Profile::Session,
            &hosts(),
            &[("local-process", caps)],
        );
        assert_eq!(
            refused.map_err(|e| e.to_string()),
            Err(
                "no configured sandbox backend can run this; local-process: isolation is none, at \
                 least process is required (Linux 6.8 has no Landlock signal scoping, which needs \
                 Linux 6.12)"
                    .to_owned()
            )
        );
    }

    #[test]
    fn each_missing_capability_refuses_a_session_and_is_named_alone() {
        type Drop = fn(&mut SandboxCaps);
        let cases: [(Drop, Missing, bool, bool); 7] = [
            // (what is taken away, what is named, refuses a task too, refuses one person too)
            (
                |c| c.data_channel = false,
                Missing::DataChannel,
                false,
                true,
            ),
            (|c| c.port = false, Missing::Port, false, true),
            (|c| c.ingress = false, Missing::Ingress, false, false),
            (
                |c| c.egress = EgressEnforcement::DenyAll,
                Missing::Egress {
                    needed: EgressEnforcement::Allowlist,
                    offered: EgressEnforcement::DenyAll,
                },
                true,
                false,
            ),
            (
                |c| c.separates_customer_code = false,
                Missing::Separation,
                true,
                false,
            ),
            (|c| c.limits_enforced = false, Missing::Limits, true, false),
            (
                |c| c.max_lifetime = Some(Duration::from_secs(60)),
                Missing::Lifetime {
                    needed: DAY,
                    offered: Duration::from_secs(60),
                },
                true,
                true,
            ),
        ];
        let several = Policy::new(InstallKind::MultiPerson, None);
        let one = Policy::new(InstallKind::SinglePerson, None);
        for (take, named, task_too, one_too) in cases {
            let mut caps = full(Isolation::Gvisor);
            take(&mut caps);
            let backends = [("b", caps)];
            let alone = Err(NoBackend {
                rejected: vec![Rejected {
                    kind: "b".into(),
                    missing: vec![named.clone()],
                }],
            });
            assert_eq!(pick(several, Profile::Session, &hosts(), &backends), alone);
            let task = pick(several, Profile::Task, &hosts(), &backends);
            assert_eq!(task.is_err(), task_too, "{named}");
            let single = pick(one, Profile::Session, &hosts(), &backends);
            assert_eq!(single.is_err(), one_too, "{named}");
        }
    }

    /// Without this a task whose files cannot be moved would start, or lose what it leaves.
    #[test]
    fn a_task_with_files_goes_past_a_backend_without_a_data_channel() {
        let without = SandboxCaps {
            data_channel: false,
            port: false,
            ..full(Isolation::Gvisor)
        };
        let with = SandboxCaps {
            port: false,
            ..full(Isolation::Gvisor)
        };
        let backends =
            [("without", &without), ("with", &with)].map(|(kind, caps)| Candidate { kind, caps });
        for install in [InstallKind::SinglePerson, InstallKind::MultiPerson] {
            let policy = Policy::new(install, None);
            let need = |manager_files| Need {
                profile: Profile::Task,
                image: None,
                egress: &Egress::DenyAll,
                lifetime: DAY,
                manager_files,
            };
            assert_eq!(choose(&policy, &need(false), &backends), Ok(0));
            assert_eq!(choose(&policy, &need(true), &backends), Ok(1));
            let refused = choose(&policy, &need(true), &backends[..1]);
            let missing =
                refused.map_err(|e| e.rejected.into_iter().flat_map(|r| r.missing).collect());
            assert_eq!(missing, Err(vec![Missing::DataChannel]));
        }
    }

    #[test]
    fn each_network_policy_asks_for_the_enforcement_it_needs() {
        let several = Policy::new(InstallKind::MultiPerson, None);
        let open = Egress::OpenMinus(Vec::new());
        for (egress, least) in [
            (&Egress::DenyAll, EgressEnforcement::DenyAll),
            (&hosts(), EgressEnforcement::Allowlist),
            // No hosts is still a list: the in-cell addresses stay reachable.
            (
                &Egress::Allowlist(std::collections::BTreeSet::new()),
                EgressEnforcement::Allowlist,
            ),
            (&open, EgressEnforcement::Allowlist),
        ] {
            for offered in [
                EgressEnforcement::None,
                EgressEnforcement::DenyAll,
                EgressEnforcement::Allowlist,
            ] {
                let mut caps = full(Isolation::Gvisor);
                caps.egress = offered;
                let got = pick(several, Profile::Task, egress, &[("b", caps)]);
                assert_eq!(got.is_ok(), offered >= least, "{egress:?} on {offered}");
            }
        }
    }

    #[test]
    fn the_admins_order_wins_among_those_that_fit_and_a_weaker_one_is_passed_over() {
        let policy = Policy::new(InstallKind::MultiPerson, None);
        let backends = [
            ("weak", full(Isolation::Process)),
            ("first", full(Isolation::Gvisor)),
            ("stronger", full(Isolation::Vm)),
        ];
        assert_eq!(pick(policy, Profile::Session, &hosts(), &backends), Ok(1));
        let refused = pick(policy, Profile::Session, &hosts(), &[]);
        assert_eq!(
            refused.map_err(|e| e.to_string()),
            Err("no sandbox backend is configured".to_owned())
        );
    }

    #[test]
    fn a_backend_that_declares_nothing_is_never_chosen_for_several() {
        let policy = Policy::new(InstallKind::MultiPerson, None);
        for profile in Profile::ALL {
            let nothing = [("b", SandboxCaps::default())];
            assert!(pick(policy, *profile, &Egress::DenyAll, &nothing).is_err());
        }
    }

    #[test]
    fn a_class_reads_back_from_its_name() {
        for &class in Isolation::ALL {
            assert_eq!(Isolation::parse(class.as_str()), Some(class));
        }
        assert_eq!(Isolation::parse("Process"), None);
    }
}
