// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Engine versions: channels and pins (CM-T7).
//!
//! `computes.engine_setting` is a channel (`stable`, the default; `lts`; `preview`), a minor line (`0.4`) or an
//! exact version. It resolves to an exact version when a member starts; a running member keeps its version. The
//! admin keeps the list of allowed versions and where each channel points (`krishiv platform engine
//! list|add|remove|default`); an organization admin may allow fewer. A pin on a job, pipeline or session picks a
//! compute that runs the version, never another version.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// A setting that names a version the admin or the organization does not allow.
pub const KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED: &str =
    "KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED";
/// No compute the caller may run on runs the pinned version, and none may be started.
pub const KRISHIV_COMPUTE_ENGINE_VERSION_UNAVAILABLE: &str =
    "KRISHIV_COMPUTE_ENGINE_VERSION_UNAVAILABLE";

/// An exact engine version, `MAJOR.MINOR.PATCH[-PRE]`. A pre-release sorts before its release.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    /// Major.
    pub major: u32,
    /// Minor.
    pub minor: u32,
    /// Patch.
    pub patch: u32,
    /// Pre-release label (`rc.1`), if any.
    pub pre: Option<String>,
}

impl Version {
    /// Parses `MAJOR.MINOR.PATCH[-PRE]`.
    ///
    /// # Errors
    /// [`EngineError::BadSetting`] for any other text.
    pub fn parse(text: &str) -> Result<Self, EngineError> {
        let bad = || EngineError::BadSetting(text.to_owned());
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => {
                if !pre_release(pre) {
                    return Err(bad());
                }
                (core, Some(pre.to_owned()))
            }
            None => (text, None),
        };
        let parts = numbers(core).ok_or_else(bad)?;
        let [major, minor, patch] = parts[..] else {
            return Err(bad());
        };
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    fn in_line(&self, major: u32, minor: u32) -> bool {
        self.major == major && self.minor == minor
    }
}

/// A SemVer pre-release: dot-separated identifiers of ASCII letters, digits and hyphens, none empty,
/// and a numeric identifier without leading zeros (`rc.0` is fine, `rc..1` and `rc.01` are not).
fn pre_release(text: &str) -> bool {
    text.split('.').all(|id| {
        !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && (id == "0" || !id.starts_with('0') || !id.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Dot-separated decimal numbers without leading zeros (`0` alone is fine).
fn numbers(text: &str) -> Option<Vec<u32>> {
    text.split('.')
        .map(|p| {
            let ok = !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p == "0" || !p.starts_with('0'));
            if ok { p.parse().ok() } else { None }
        })
        .collect()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => pre_release_cmp(a, b),
            })
    }
}

/// Semver's pre-release order: dot-separated parts left to right, numeric parts as numbers and below text parts, text
/// parts as ASCII, and fewer parts first when all shared ones are equal. Numbers compare by length, then digits (no
/// overflow; parts are equal only when their text is, so `Ord` agrees with `Eq`).
fn pre_release_cmp(a: &str, b: &str) -> Ordering {
    let numeric = |p: &str| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit());
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (numeric(x), numeric(y)) {
                    (true, true) => x.len().cmp(&y.len()).then_with(|| x.cmp(y)),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => x.cmp(y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// A release channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Channel {
    /// The default.
    Stable,
    /// Long-term support.
    Lts,
    /// The next release, ahead of `stable`.
    Preview,
}

impl Channel {
    /// Every channel.
    pub const ALL: [Self; 3] = [Self::Stable, Self::Lts, Self::Preview];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Lts => "lts",
            Self::Preview => "preview",
        }
    }
}

/// `computes.engine_setting`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EngineSetting {
    /// Follow a channel.
    Channel(Channel),
    /// The newest allowed release of a minor line.
    Line {
        /// Major.
        major: u32,
        /// Minor.
        minor: u32,
    },
    /// Exactly this version.
    Exact(Version),
}

impl Default for EngineSetting {
    fn default() -> Self {
        Self::Channel(Channel::Stable)
    }
}

impl EngineSetting {
    /// Parses the stored word or a request's `engine` field.
    ///
    /// # Errors
    /// [`EngineError::BadSetting`].
    pub fn parse(text: &str) -> Result<Self, EngineError> {
        if let Some(c) = Channel::ALL.into_iter().find(|c| c.as_str() == text) {
            return Ok(Self::Channel(c));
        }
        if !text.contains('-')
            && let Some(parts) = numbers(text)
            && let [major, minor] = parts[..]
        {
            return Ok(Self::Line { major, minor });
        }
        Version::parse(text).map(Self::Exact)
    }
}

impl EngineSetting {
    /// The setting of a new compute that stays on the engine it was made with: `installed`'s minor line, which its
    /// patch releases match too, or exactly a pre-release, which no line matches.
    #[must_use]
    pub fn staying_on(installed: &Version) -> Self {
        if installed.pre.is_some() {
            Self::Exact(installed.clone())
        } else {
            Self::Line {
                major: installed.major,
                minor: installed.minor,
            }
        }
    }
}

/// Whether a release whose one engine is `shipped` has the version `setting` names. A member starts on the shipped
/// engine either way; when this is `false`, the compute says so. A text that is no setting or no version is not met.
#[must_use]
pub fn meets(shipped: &str, setting: &str) -> bool {
    match (Version::parse(shipped), EngineSetting::parse(setting)) {
        (Ok(shipped), Ok(setting)) => EngineCatalog::installed(shipped)
            .resolve(&setting, None)
            .is_ok(),
        _ => shipped == setting,
    }
}

impl fmt::Display for EngineSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Channel(c) => f.write_str(c.as_str()),
            Self::Line { major, minor } => write!(f, "{major}.{minor}"),
            Self::Exact(v) => v.fmt(f),
        }
    }
}

/// Why a setting or a pin is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// Not a channel, a minor line or an exact version.
    BadSetting(String),
    /// Allowed nowhere (the admin's list, the organization's, or a channel with no version).
    NotAllowed(String),
    /// The admin's channel points at a version outside the admin's list.
    ChannelOutsideList(Channel, Version),
    /// No compute runs the pinned version and none may start.
    Unavailable(String),
}

impl EngineError {
    /// The error class.
    #[must_use]
    pub const fn error_class(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => KRISHIV_COMPUTE_ENGINE_VERSION_UNAVAILABLE,
            Self::BadSetting(_) | Self::NotAllowed(_) | Self::ChannelOutsideList(..) => {
                KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED
            }
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadSetting(s) => write!(
                f,
                "engine {s:?} is not a channel, a minor line or an exact version"
            ),
            Self::NotAllowed(s) => write!(f, "engine {s} is not allowed"),
            Self::ChannelOutsideList(c, v) => write!(
                f,
                "channel {} points at {v}, which the allowed list does not have",
                c.as_str()
            ),
            Self::Unavailable(s) => write!(
                f,
                "no compute you may run on runs engine {s}, and none can be started"
            ),
        }
    }
}

impl std::error::Error for EngineError {}

/// The admin's engine list: allowed versions and where each channel points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineCatalog {
    allowed: BTreeSet<Version>,
    channels: BTreeMap<Channel, Version>,
}

impl EngineCatalog {
    /// A catalog; every channel must point into `allowed`.
    ///
    /// # Errors
    /// [`EngineError::ChannelOutsideList`].
    pub fn new(
        allowed: BTreeSet<Version>,
        channels: BTreeMap<Channel, Version>,
    ) -> Result<Self, EngineError> {
        for (c, v) in &channels {
            if !allowed.contains(v) {
                return Err(EngineError::ChannelOutsideList(*c, v.clone()));
            }
        }
        Ok(Self { allowed, channels })
    }

    /// The catalog of an install that has one engine and no list: `installed` alone, which `stable` points at. `lts`
    /// and `preview` point nowhere, so they are refused.
    #[must_use]
    pub fn installed(installed: Version) -> Self {
        Self {
            allowed: BTreeSet::from([installed.clone()]),
            channels: BTreeMap::from([(Channel::Stable, installed)]),
        }
    }

    /// The allowed versions, oldest first (`krishiv platform engine list`).
    #[must_use]
    pub const fn allowed(&self) -> &BTreeSet<Version> {
        &self.allowed
    }

    /// Where a channel points, if anywhere.
    #[must_use]
    pub fn channel(&self, c: Channel) -> Option<&Version> {
        self.channels.get(&c)
    }

    /// Resolves a setting to the exact version a starting member runs, within the admin's list and the
    /// organization's (`org`: `None` = no further restriction). A minor line takes its newest release (never a
    /// pre-release).
    ///
    /// # Errors
    /// [`EngineError::NotAllowed`] when nothing allowed matches.
    pub fn resolve(
        &self,
        setting: &EngineSetting,
        org: Option<&BTreeSet<Version>>,
    ) -> Result<Version, EngineError> {
        let ok = |v: &Version| self.allowed.contains(v) && org.is_none_or(|o| o.contains(v));
        let found = match setting {
            EngineSetting::Channel(c) => self.channels.get(c).filter(|v| ok(v)),
            EngineSetting::Line { major, minor } => self
                .allowed
                .iter()
                .rev()
                .find(|v| v.pre.is_none() && v.in_line(*major, *minor) && ok(v)),
            EngineSetting::Exact(v) => Some(v).filter(|v| ok(v)),
        };
        found
            .cloned()
            .ok_or_else(|| EngineError::NotAllowed(setting.to_string()))
    }
}

/// A compute a pin could run on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinCandidate<'a> {
    /// The compute's name.
    pub name: &'a str,
    /// The version of its member that takes new sessions, or the version a start would resolve to.
    pub version: &'a Version,
    /// Whether that member is running now.
    pub running: bool,
    /// Whether the caller may `RUN` on it.
    pub may_run: bool,
    /// Whether plan and quota allow starting it (only asked when it is not running).
    pub can_start: bool,
}

/// Picks the compute for a pinned job, pipeline or session: a running compute the caller may run on that runs
/// the version, else one that may be started, in the candidates' order. The pin is resolved first, so a
/// channel or a line pins the version it resolves to now.
///
/// # Errors
/// [`EngineError::NotAllowed`] from the resolution, [`EngineError::Unavailable`] when no candidate fits.
pub fn choose_compute<'a>(
    catalog: &EngineCatalog,
    pin: &EngineSetting,
    org: Option<&BTreeSet<Version>>,
    candidates: &[PinCandidate<'a>],
) -> Result<&'a str, EngineError> {
    let want = catalog.resolve(pin, org)?;
    let fits = |c: &&PinCandidate<'a>| c.may_run && *c.version == want;
    candidates
        .iter()
        .filter(fits)
        .find(|c| c.running)
        .or_else(|| candidates.iter().filter(fits).find(|c| c.can_start))
        .map(|c| c.name)
        .ok_or_else(|| EngineError::Unavailable(want.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn v(s: &str) -> Result<Version, EngineError> {
        Version::parse(s)
    }

    fn catalog() -> Result<EngineCatalog, EngineError> {
        let allowed = ["0.3.1", "0.4.0", "0.4.2", "0.4.3-rc.1", "0.5.0-rc.1"]
            .into_iter()
            .map(v)
            .collect::<Result<_, _>>()?;
        let channels = [
            (Channel::Lts, v("0.3.1")?),
            (Channel::Stable, v("0.4.2")?),
            (Channel::Preview, v("0.5.0-rc.1")?),
        ]
        .into_iter()
        .collect();
        EngineCatalog::new(allowed, channels)
    }

    #[test]
    fn versions_parse_and_order() -> TestResult {
        assert_eq!(v("0.4.2")?.to_string(), "0.4.2");
        assert_eq!(v("1.0.0-rc.2")?.to_string(), "1.0.0-rc.2");
        for good in [
            "1.0.0-rc.0",
            "1.0.0-0",
            "1.0.0-0a.1",
            "1.0.0-rc.10",
            "1.0.0-rc-1",
            "1.0.0-x-y.1",
            "1.0.0--",
        ] {
            assert_eq!(v(good)?.to_string(), good);
        }
        assert!(v("0.4.3-rc.1")? < v("0.4.3")?);
        assert!(v("0.4.3-rc.1")? < v("0.4.3-rc.2")?);
        assert!(v("0.5.0-rc.2")? < v("0.5.0-rc.10")?);
        assert!(v("1.0.0-alpha")? < v("1.0.0-alpha.1")?);
        assert!(v("1.0.0-alpha.1")? < v("1.0.0-alpha.beta")?);
        assert!(v("1.0.0-beta.11")? < v("1.0.0-rc.1")?);
        assert!(v("1.0.0-rc.9")? > v("1.0.0-rc.1")?);
        assert_eq!(v("1.0.0-rc.3")?.cmp(&v("1.0.0-rc.3")?), Ordering::Equal);
        assert!(v("0.4.10")? > v("0.4.9")?);
        assert_eq!(v("0.4.2")?.cmp(&v("0.4.2")?), Ordering::Equal);
        assert_eq!(
            v("1.0.0")?.partial_cmp(&v("1.0.0-rc.1")?),
            Some(Ordering::Greater)
        );
        for bad in [
            "",
            "0.4",
            "0.4.2.1",
            "0.04.1",
            "a.b.c",
            "0.4.2-",
            "0.4.2-r c",
            "-1.0.0",
            "1.0.0-rc..1",
            "1.0.0-.rc",
            "1.0.0-rc.",
            "1.0.0-rc.01",
            "1.0.0-00",
        ] {
            let err = Version::parse(bad).err().ok_or("expected an error")?;
            assert_eq!(err, EngineError::BadSetting(bad.into()), "{bad:?}");
        }
        Ok(())
    }

    #[test]
    fn settings_parse_and_print() -> TestResult {
        assert_eq!(
            EngineSetting::default(),
            EngineSetting::Channel(Channel::Stable)
        );
        for word in ["stable", "lts", "preview", "0.4", "0.4.2", "0.5.0-rc.1"] {
            assert_eq!(EngineSetting::parse(word)?.to_string(), word);
        }
        assert_eq!(
            EngineSetting::parse("0.4"),
            Ok(EngineSetting::Line { major: 0, minor: 4 })
        );
        let bad = EngineSetting::parse("latest")
            .err()
            .ok_or("expected an error")?;
        assert_eq!(
            bad.error_class(),
            KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED
        );
        assert!(bad.to_string().contains("\"latest\""));
        assert!(EngineSetting::parse("0").is_err());
        assert!(EngineSetting::parse("0.4-rc").is_err());
        Ok(())
    }

    #[test]
    fn catalog_refuses_a_channel_outside_the_list() -> TestResult {
        let allowed = [v("0.4.2")?].into_iter().collect();
        let channels = [(Channel::Stable, v("0.4.3")?)].into_iter().collect();
        let err = EngineCatalog::new(allowed, channels)
            .err()
            .ok_or("expected an error")?;
        assert_eq!(
            err,
            EngineError::ChannelOutsideList(Channel::Stable, v("0.4.3")?)
        );
        assert_eq!(
            err.to_string(),
            "channel stable points at 0.4.3, which the allowed list does not have"
        );
        assert_eq!(
            err.error_class(),
            KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED
        );
        Ok(())
    }

    #[test]
    fn a_new_compute_stays_on_the_line_or_on_the_exact_pre_release() -> TestResult {
        for (installed, setting) in [
            ("0.4.0", "0.4"),
            ("1.12.3", "1.12"),
            ("0.5.0-rc.1", "0.5.0-rc.1"),
        ] {
            let stays = EngineSetting::staying_on(&v(installed)?);
            assert_eq!(stays.to_string(), setting);
            assert!(meets(installed, setting), "{installed}");
        }
        Ok(())
    }

    #[test]
    fn a_release_meets_stable_its_line_and_its_version_only() {
        for setting in ["stable", "0.5", "0.5.1"] {
            assert!(meets("0.5.1", setting), "{setting}");
        }
        for setting in ["0.4", "0.5.0", "lts", "preview", "nonsense"] {
            assert!(!meets("0.5.1", setting), "{setting}");
        }
        // A line never matches a pre-release.
        assert!(!meets("0.5.0-rc.1", "0.5"));
        assert!(meets("0.5.0-rc.1", "stable"));
    }

    #[test]
    fn an_installed_engine_is_what_stable_its_line_and_its_version_resolve_to() -> TestResult {
        let c = EngineCatalog::installed(v("0.3.1")?);
        for named in ["stable", "0.3", "0.3.1"] {
            assert_eq!(
                c.resolve(&EngineSetting::parse(named)?, None),
                Ok(v("0.3.1")?)
            );
        }
        for other in ["lts", "preview", "0.4", "0.3.0"] {
            assert!(
                c.resolve(&EngineSetting::parse(other)?, None).is_err(),
                "{other}"
            );
        }
        Ok(())
    }

    #[test]
    fn resolution_of_each_setting() -> TestResult {
        let c = catalog()?;
        assert_eq!(c.allowed().len(), 5);
        assert_eq!(c.channel(Channel::Lts), Some(&v("0.3.1")?));
        let r = |s: &str| c.resolve(&EngineSetting::parse(s)?, None);
        assert_eq!(r("stable"), Ok(v("0.4.2")?));
        assert_eq!(r("lts"), Ok(v("0.3.1")?));
        assert_eq!(r("preview"), Ok(v("0.5.0-rc.1")?));
        // A line takes its newest release, never the pre-release.
        assert_eq!(r("0.4"), Ok(v("0.4.2")?));
        assert_eq!(r("0.3"), Ok(v("0.3.1")?));
        assert_eq!(r("0.4.0"), Ok(v("0.4.0")?));
        assert_eq!(r("0.4.3-rc.1"), Ok(v("0.4.3-rc.1")?));
        // Only a pre-release in the line, or nothing: not allowed.
        assert_eq!(r("0.5"), Err(EngineError::NotAllowed("0.5".into())));
        let exact = r("0.4.1").err().ok_or("expected an error")?;
        assert_eq!(exact.to_string(), "engine 0.4.1 is not allowed");
        Ok(())
    }

    #[test]
    fn organization_list_restricts_further() -> TestResult {
        let c = catalog()?;
        let org: BTreeSet<Version> = [v("0.3.1")?, v("0.4.0")?].into_iter().collect();
        let r = |s: &str| c.resolve(&EngineSetting::parse(s)?, Some(&org));
        assert_eq!(r("lts"), Ok(v("0.3.1")?));
        // `stable` points at a version the organization does not allow.
        assert_eq!(r("stable"), Err(EngineError::NotAllowed("stable".into())));
        // The line falls back to the newest the organization allows.
        assert_eq!(r("0.4"), Ok(v("0.4.0")?));
        assert!(r("0.4.2").is_err());
        // A channel the admin never set.
        let bare = EngineCatalog::new([v("0.4.2")?].into_iter().collect(), BTreeMap::new())?;
        assert!(bare.resolve(&EngineSetting::default(), None).is_err());
        Ok(())
    }

    #[test]
    fn a_pin_picks_a_running_compute_then_a_startable_one() -> TestResult {
        let c = catalog()?;
        let (v42, v40) = (v("0.4.2")?, v("0.4.0")?);
        let cand = |name, version, running, may_run, can_start| PinCandidate {
            name,
            version,
            running,
            may_run,
            can_start,
        };
        let pin = EngineSetting::parse("0.4.2")?;
        let list = [
            cand("other-version", &v40, true, true, true),
            cand("no-run", &v42, true, false, true),
            cand("stopped", &v42, false, true, true),
            cand("running", &v42, true, true, false),
        ];
        assert_eq!(choose_compute(&c, &pin, None, &list), Ok("running"));
        assert_eq!(choose_compute(&c, &pin, None, &list[..3]), Ok("stopped"));
        // A channel pin uses the version it resolves to now.
        assert_eq!(
            choose_compute(&c, &EngineSetting::default(), None, &list[..3]),
            Ok("stopped")
        );
        // Never another version.
        let none = choose_compute(
            &c,
            &pin,
            None,
            &[
                cand("other-version", &v40, true, true, true),
                cand("cannot-start", &v42, false, true, false),
            ],
        )
        .err()
        .ok_or("expected an error")?;
        assert_eq!(none, EngineError::Unavailable("0.4.2".into()));
        assert_eq!(
            none.error_class(),
            KRISHIV_COMPUTE_ENGINE_VERSION_UNAVAILABLE
        );
        assert!(none.to_string().contains("engine 0.4.2"));
        // A pin outside the list is refused before any compute is looked at.
        let outside = EngineSetting::parse("0.4.1")?;
        assert_eq!(
            choose_compute(&c, &outside, None, &list),
            Err(EngineError::NotAllowed("0.4.1".into()))
        );
        Ok(())
    }
}
