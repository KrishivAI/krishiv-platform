// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a compute policy allows, and why a compute breaks one.
//! Pure: the routes read the policies and the computes and ask here.
//!
//! The spec names the fields but not how several policies combine. The rules here:
//! - a principal with no policy is not restricted;
//! - a policy of the person replaces the policies of their teams;
//! - with several, one of them must allow the whole compute: a size of one is not combined with the idle range of
//!   another;
//! - `max_computes` is the largest of the applicable ones, and one policy without it is no limit.

use std::collections::BTreeSet;

use uuid::Uuid;

use crate::settings::Profile;

/// Whom a policy is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    /// Every member of a team.
    Team(Uuid),
    /// One person or service principal.
    Person(Uuid),
}

/// One policy. A `None` field restricts nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Whom it is for.
    pub subject: Subject,
    /// The only sizes that may be chosen.
    pub sizes_allowed: Option<BTreeSet<String>>,
    /// The largest size, by the install's list.
    pub max_size: Option<String>,
    /// The shortest idle timeout, in seconds.
    pub idle_min: Option<u32>,
    /// The longest idle timeout, in seconds.
    pub idle_max: Option<u32>,
    /// Whether a compute may be left always on.
    pub never_allowed: bool,
    /// How many computes the subject may own at once.
    pub max_computes: Option<u32>,
    /// The only workload profiles that may be chosen.
    pub profiles_allowed: Option<BTreeSet<Profile>>,
}

/// A compute's idle stop, as a policy sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idle {
    /// Stops after this many idle seconds.
    After(u32),
    /// Always on.
    Never,
    /// The profile takes no idle timeout (a job compute, a pipeline).
    NotApplicable,
}

/// What of a compute a policy looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts<'a> {
    /// The size's name.
    pub size: &'a str,
    /// The workload profile.
    pub profile: Profile,
    /// The idle stop.
    pub idle: Idle,
}

/// One way a compute breaks a policy. The words are what the compliance list and a refusal say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// The size is not in `sizes_allowed`, or is above `max_size`.
    Size,
    /// The profile is not in `profiles_allowed`.
    Profile,
    /// The idle timeout is under `idle_min`.
    IdleTooShort,
    /// The idle timeout is over `idle_max`.
    IdleTooLong,
    /// Always on without `never_allowed`.
    NeverStops,
}

impl Violation {
    /// The stable word of the API.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Profile => "profile",
            Self::IdleTooShort => "idle_too_short",
            Self::IdleTooLong => "idle_too_long",
            Self::NeverStops => "never_stops",
        }
    }
}

impl Policy {
    /// `sizes` is the install's list, smallest first. A size or `max_size` the list lacks is not allowed.
    fn allows_size(&self, size: &str, sizes: &[&str]) -> bool {
        let rank = |name: &str| sizes.iter().position(|s| *s == name);
        let listed = self
            .sizes_allowed
            .as_ref()
            .is_none_or(|allowed| allowed.contains(size));
        let under = self.max_size.as_deref().is_none_or(|max| {
            rank(size)
                .zip(rank(max))
                .is_some_and(|(size, max)| size <= max)
        });
        listed && under
    }

    /// `sizes` as in [`Policy::allows_size`].
    fn violations(&self, compute: Facts<'_>, sizes: &[&str]) -> Vec<Violation> {
        let mut found = Vec::new();
        if !self.allows_size(compute.size, sizes) {
            found.push(Violation::Size);
        }
        if self
            .profiles_allowed
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&compute.profile))
        {
            found.push(Violation::Profile);
        }
        match compute.idle {
            Idle::After(s) if self.idle_min.is_some_and(|min| s < min) => {
                found.push(Violation::IdleTooShort);
            }
            Idle::After(s) if self.idle_max.is_some_and(|max| s > max) => {
                found.push(Violation::IdleTooLong);
            }
            Idle::Never if !self.never_allowed => found.push(Violation::NeverStops),
            Idle::After(_) | Idle::Never | Idle::NotApplicable => {}
        }
        found
    }
}

/// The policies that hold for `principal`, a member of `teams`. Empty: nothing is restricted.
#[must_use]
pub fn applicable<'a>(policies: &'a [Policy], principal: Uuid, teams: &[Uuid]) -> Vec<&'a Policy> {
    let own: Vec<&Policy> = policies
        .iter()
        .filter(|p| p.subject == Subject::Person(principal))
        .collect();
    if !own.is_empty() {
        return own;
    }
    policies
        .iter()
        .filter(|p| matches!(p.subject, Subject::Team(t) if teams.contains(&t)))
        .collect()
}

/// Why `compute` is not allowed: nothing when one of `applicable` allows it, else what the closest one refuses
/// (the fewest violations, the first of equals).
#[must_use]
pub fn violations(applicable: &[&Policy], compute: Facts<'_>, sizes: &[&str]) -> Vec<Violation> {
    applicable
        .iter()
        .map(|p| p.violations(compute, sizes))
        .min_by_key(Vec::len)
        .unwrap_or_default()
}

/// Whether one of `applicable` allows the size, or none applies. The only limit of a job compute.
#[must_use]
pub fn allows_size(applicable: &[&Policy], size: &str, sizes: &[&str]) -> bool {
    applicable.is_empty() || applicable.iter().any(|p| p.allows_size(size, sizes))
}

/// How many computes the applicable policies let one principal own; `None` is no limit.
#[must_use]
pub fn max_computes(applicable: &[&Policy]) -> Option<u32> {
    applicable
        .iter()
        .map(|p| p.max_computes)
        .collect::<Option<Vec<_>>>()
        .and_then(|limits| limits.into_iter().max())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: [&str; 3] = ["XS", "S", "M"];
    const PERSON: Uuid = Uuid::from_u128(1);
    const TEAM: Uuid = Uuid::from_u128(2);
    const OTHER: Uuid = Uuid::from_u128(3);

    fn policy(subject: Subject) -> Policy {
        Policy {
            subject,
            sizes_allowed: None,
            max_size: None,
            idle_min: None,
            idle_max: None,
            never_allowed: false,
            max_computes: None,
            profiles_allowed: None,
        }
    }

    fn sql(size: &str, idle: Idle) -> Facts<'_> {
        Facts {
            size,
            profile: Profile::Sql,
            idle,
        }
    }

    #[test]
    fn no_policy_restricts_nothing() {
        assert!(violations(&[], sql("M", Idle::Never), &SIZES).is_empty());
        assert_eq!(max_computes(&[]), None);
    }

    #[test]
    fn a_size_above_the_maximum_or_outside_the_list_is_refused() {
        let max = Policy {
            max_size: Some("S".to_owned()),
            ..policy(Subject::Team(TEAM))
        };
        let only = Policy {
            sizes_allowed: Some(BTreeSet::from(["XS".to_owned()])),
            ..policy(Subject::Team(TEAM))
        };
        for (p, size, ok) in [
            (&max, "XS", true),
            (&max, "S", true),
            (&max, "M", false),
            (&max, "XXL", false),
            (&only, "XS", true),
            (&only, "S", false),
        ] {
            let found = violations(&[p], sql(size, Idle::After(600)), &SIZES);
            assert_eq!(found.is_empty(), ok, "{size}: {found:?}");
        }
    }

    #[test]
    fn idle_stop_is_held_to_the_range_and_to_never() {
        let p = Policy {
            idle_min: Some(300),
            idle_max: Some(3600),
            ..policy(Subject::Team(TEAM))
        };
        for (idle, found) in [
            (Idle::After(299), vec![Violation::IdleTooShort]),
            (Idle::After(300), vec![]),
            (Idle::After(3600), vec![]),
            (Idle::After(3601), vec![Violation::IdleTooLong]),
            (Idle::Never, vec![Violation::NeverStops]),
            (Idle::NotApplicable, vec![]),
        ] {
            assert_eq!(violations(&[&p], sql("S", idle), &SIZES), found, "{idle:?}");
        }
        let never = Policy {
            never_allowed: true,
            ..p
        };
        assert!(violations(&[&never], sql("S", Idle::Never), &SIZES).is_empty());
    }

    #[test]
    fn a_profile_outside_the_list_is_refused() {
        let p = Policy {
            profiles_allowed: Some(BTreeSet::from([Profile::Notebook])),
            ..policy(Subject::Team(TEAM))
        };
        assert_eq!(
            violations(&[&p], sql("S", Idle::After(600)), &SIZES),
            vec![Violation::Profile]
        );
    }

    #[test]
    fn one_policy_must_allow_the_whole_compute() {
        let large = Policy {
            max_size: Some("M".to_owned()),
            idle_max: Some(600),
            ..policy(Subject::Team(TEAM))
        };
        let long = Policy {
            max_size: Some("XS".to_owned()),
            idle_max: Some(7200),
            ..policy(Subject::Team(OTHER))
        };
        let both = [&large, &long];
        assert!(violations(&both, sql("M", Idle::After(600)), &SIZES).is_empty());
        assert!(violations(&both, sql("XS", Idle::After(7200)), &SIZES).is_empty());
        // The size of one and the idle range of the other.
        assert_eq!(
            violations(&both, sql("M", Idle::After(7200)), &SIZES),
            vec![Violation::IdleTooLong]
        );
    }

    #[test]
    fn a_persons_policy_replaces_their_teams() {
        let team = Policy {
            max_size: Some("M".to_owned()),
            ..policy(Subject::Team(TEAM))
        };
        let own = Policy {
            max_size: Some("XS".to_owned()),
            ..policy(Subject::Person(PERSON))
        };
        let other = policy(Subject::Team(OTHER));
        let all = [team.clone(), own.clone(), other];
        assert_eq!(applicable(&all, PERSON, &[TEAM]), vec![&own]);
        assert_eq!(applicable(&all, OTHER, &[TEAM]), vec![&team]);
        assert!(applicable(&all, OTHER, &[]).is_empty());
    }

    #[test]
    fn max_computes_is_the_largest_and_one_without_is_no_limit() {
        let two = Policy {
            max_computes: Some(2),
            ..policy(Subject::Team(TEAM))
        };
        let five = Policy {
            max_computes: Some(5),
            ..policy(Subject::Team(OTHER))
        };
        let open = policy(Subject::Team(OTHER));
        assert_eq!(max_computes(&[&two, &five]), Some(5));
        assert_eq!(max_computes(&[&two, &open]), None);
    }
}
