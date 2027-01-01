// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Compute sizes and the install's global budget (CM-T6).
//!
//! Sizes are not stored: `platformd` builds the list once at start ([`SizeList::open_default`], with the rates of
//! `[compute.cost_per_hour]` in `platformd.toml`) and holds it in memory. Members and intervals copy the size name they ran at, so a size that a compute still uses may not be
//! removed from the list.

use krishiv_platform_types::Currency;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Deserialize;

/// A size name the list does not have.
pub const KRISHIV_COMPUTE_SIZE_UNKNOWN: &str = "KRISHIV_COMPUTE_SIZE_UNKNOWN";
/// A size list `platformd` refuses at start.
pub const KRISHIV_COMPUTE_SIZE_INVALID: &str = "KRISHIV_COMPUTE_SIZE_INVALID";
/// A size the list has but marks unavailable.
pub const KRISHIV_COMPUTE_SIZE_NOT_ALLOWED: &str = "KRISHIV_COMPUTE_SIZE_NOT_ALLOWED";
/// A start that would take the running computes past the install's budget.
pub const KRISHIV_COMPUTE_QUOTA_EXCEEDED: &str = "KRISHIV_COMPUTE_QUOTA_EXCEEDED";

const GIB: u64 = 1 << 30;
const GB: u64 = 1_000_000_000;

/// One size of the install's list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    /// The name computes, members and intervals carry.
    pub name: String,
    /// CPU cores.
    pub cpu: u32,
    /// Memory in bytes.
    pub memory_bytes: u64,
    /// Local disk in bytes (0 = none).
    #[serde(default)]
    pub local_disk_bytes: u64,
    /// Machines per member; 1 until engine P5's distributed mode.
    #[serde(default = "one")]
    pub machines: u32,
    /// Credits an hour (cloud only; `None` in the open edition).
    #[serde(default)]
    pub credits_per_hour: Option<u32>,
    /// The admin's own cost an hour, in the admin's currency's smallest unit (open edition's Usage page).
    #[serde(default)]
    pub cost_per_hour: Option<u64>,
    /// Whether new computes may take it; existing ones keep running.
    #[serde(default = "yes")]
    pub available: bool,
}

const fn one() -> u32 {
    1
}

const fn yes() -> bool {
    true
}

impl Size {
    fn single(name: &str, cpu: u32, memory_gib: u64, disk_gb: u64) -> Self {
        Self {
            name: name.to_owned(),
            cpu,
            memory_bytes: memory_gib * GIB,
            local_disk_bytes: disk_gb * GB,
            machines: 1,
            credits_per_hour: None,
            cost_per_hour: None,
            available: true,
        }
    }
}

/// Why `platformd` refuses its size list, or a size request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SizeError {
    /// The list is empty.
    Empty,
    /// A name is empty or has spaces around it.
    BadName(String),
    /// A name appears twice.
    DuplicateName(String),
    /// A size has no CPU, no memory or no machine.
    NotPositive(String),
    /// A size spans more than one machine (needs distributed mode, engine P5).
    NeedsDistributedMode(String),
    /// Sizes that computes still use are missing from the list: size name to compute names.
    RemovedInUse(BTreeMap<String, BTreeSet<String>>),
    /// No size of that name.
    Unknown(String),
    /// The size is in the list but not available for new computes.
    NotAvailable(String),
}

impl SizeError {
    /// The error class.
    #[must_use]
    pub const fn error_class(&self) -> &'static str {
        match self {
            Self::Unknown(_) => KRISHIV_COMPUTE_SIZE_UNKNOWN,
            Self::NotAvailable(_) => KRISHIV_COMPUTE_SIZE_NOT_ALLOWED,
            Self::Empty
            | Self::BadName(_)
            | Self::DuplicateName(_)
            | Self::NotPositive(_)
            | Self::NeedsDistributedMode(_)
            | Self::RemovedInUse(_) => KRISHIV_COMPUTE_SIZE_INVALID,
        }
    }
}

impl fmt::Display for SizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the size list is empty"),
            Self::BadName(n) => write!(f, "size name {n:?} is empty or has spaces around it"),
            Self::DuplicateName(n) => write!(f, "size name {n:?} appears twice"),
            Self::NotPositive(n) => {
                write!(
                    f,
                    "size {n:?} needs a positive cpu, memory_bytes and machines"
                )
            }
            Self::NeedsDistributedMode(n) => {
                write!(f, "size {n:?} has machines > 1: needs distributed mode")
            }
            Self::RemovedInUse(used) => {
                f.write_str("sizes in use are missing from the list:")?;
                for (size, computes) in used {
                    let names: Vec<&str> = computes.iter().map(String::as_str).collect();
                    write!(f, " {size} (computes {})", names.join(", "))?;
                }
                Ok(())
            }
            Self::Unknown(n) => write!(f, "no compute size {n:?}"),
            Self::NotAvailable(n) => write!(f, "compute size {n:?} is not available"),
        }
    }
}

impl std::error::Error for SizeError {}

/// The validated size list, in the admin's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeList {
    sizes: Vec<Size>,
    /// What the rates are in.
    currency: Option<Currency>,
}

impl SizeList {
    /// With the currency the rates are in.
    #[must_use]
    pub fn priced_in(mut self, currency: Currency) -> Self {
        self.currency = Some(currency);
        self
    }

    /// What the rates are in; `None` when the operator set none.
    #[must_use]
    pub fn currency(&self) -> Option<Currency> {
        self.currency
    }

    /// Validates the admin's list: at least one size, names unique, non-empty and without spaces around them,
    /// CPU, memory and machines positive, one machine per size.
    ///
    /// # Errors
    /// The first rule a size breaks, in list order.
    pub fn new(sizes: Vec<Size>) -> Result<Self, SizeError> {
        if sizes.is_empty() {
            return Err(SizeError::Empty);
        }
        let mut seen = BTreeSet::new();
        for size in &sizes {
            if size.name.trim().is_empty() || size.name.trim() != size.name {
                return Err(SizeError::BadName(size.name.clone()));
            }
            if !seen.insert(size.name.as_str()) {
                return Err(SizeError::DuplicateName(size.name.clone()));
            }
            if size.cpu == 0 || size.memory_bytes == 0 || size.machines == 0 {
                return Err(SizeError::NotPositive(size.name.clone()));
            }
            if size.machines != 1 {
                return Err(SizeError::NeedsDistributedMode(size.name.clone()));
            }
        }
        Ok(Self {
            sizes,
            currency: None,
        })
    }

    /// The shipped default: the C1 ladder's single-machine rows with the same names, so that Rath
    /// projects move unchanged between the open edition and the cloud.
    #[must_use]
    pub fn open_default() -> Self {
        Self {
            sizes: vec![
                Size::single("XS", 4, 16, 50),
                Size::single("S", 8, 32, 100),
                Size::single("M", 16, 64, 200),
                Size::single("L", 32, 128, 400),
                Size::single("XL", 64, 256, 800),
            ],
            currency: None,
        }
    }

    /// The list with the admin's cost of an hour on the sizes `rates` names, in the currency's smallest unit. A size
    /// it does not name keeps no cost.
    ///
    /// # Errors
    /// [`SizeError::Unknown`] for a name the list does not have.
    pub fn with_rates(mut self, rates: &BTreeMap<String, u64>) -> Result<Self, SizeError> {
        for (name, rate) in rates {
            let size = self
                .sizes
                .iter_mut()
                .find(|size| size.name == *name)
                .ok_or_else(|| SizeError::Unknown(name.clone()))?;
            size.cost_per_hour = Some(*rate);
        }
        Ok(self)
    }

    /// Every size, in the admin's order (the admin API's read-only list).
    #[must_use]
    pub fn all(&self) -> &[Size] {
        &self.sizes
    }

    /// The size of that name, available or not (a running compute keeps its size).
    ///
    /// # Errors
    /// [`SizeError::Unknown`].
    pub fn get(&self, name: &str) -> Result<&Size, SizeError> {
        self.sizes
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| SizeError::Unknown(name.to_owned()))
    }

    /// The size a create or a resize may ask for: known and available.
    ///
    /// # Errors
    /// [`SizeError::Unknown`] or [`SizeError::NotAvailable`].
    pub fn for_new(&self, name: &str) -> Result<&Size, SizeError> {
        let size = self.get(name)?;
        if size.available {
            Ok(size)
        } else {
            Err(SizeError::NotAvailable(name.to_owned()))
        }
    }

    /// The start check against the stored computes: every size a live compute names is still in the list.
    ///
    /// # Errors
    /// [`SizeError::RemovedInUse`] with every missing size and the computes that use it.
    pub fn check_in_use<'a>(
        &self,
        used: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(), SizeError> {
        let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (compute, size) in used {
            if self.get(size).is_err() {
                missing
                    .entry(size.to_owned())
                    .or_default()
                    .insert(compute.to_owned());
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(SizeError::RemovedInUse(missing))
        }
    }
}

/// The install's global budget (`platformd.toml` `[compute.budget]`): total CPU and memory across running
/// computes. A missing bound does not limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// Total CPU cores.
    #[serde(default)]
    pub cpu: Option<u64>,
    /// Total memory in bytes.
    #[serde(default)]
    pub memory_bytes: Option<u64>,
}

/// The bound a start would pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetExceeded {
    /// `cpu` or `memory_bytes`: the budget's name in `platformd.toml`.
    pub budget: &'static str,
    /// The bound.
    pub limit: u64,
    /// What the running computes plus the start would use.
    pub would_use: u64,
}

impl BudgetExceeded {
    /// The error class.
    #[must_use]
    pub const fn error_class(self) -> &'static str {
        KRISHIV_COMPUTE_QUOTA_EXCEEDED
    }
}

impl fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the install's compute budget {} is {}; this start would use {}",
            self.budget, self.limit, self.would_use
        )
    }
}

impl std::error::Error for BudgetExceeded {}

impl Budget {
    /// Whether a member of `starting` may start beside the members running at `running` (one entry per running
    /// member, so a resize's two members both count). CPU is checked before memory.
    ///
    /// # Errors
    /// The first bound the start would pass.
    pub fn admit<'a>(
        &self,
        running: impl IntoIterator<Item = &'a Size>,
        starting: &Size,
    ) -> Result<(), BudgetExceeded> {
        let (mut cpu, mut memory) = (
            u64::from(starting.cpu) * u64::from(starting.machines),
            starting
                .memory_bytes
                .saturating_mul(u64::from(starting.machines)),
        );
        for size in running {
            let m = u64::from(size.machines);
            cpu = cpu.saturating_add(u64::from(size.cpu) * m);
            memory = memory.saturating_add(size.memory_bytes.saturating_mul(m));
        }
        if let Some(limit) = self.cpu
            && cpu > limit
        {
            return Err(BudgetExceeded {
                budget: "cpu",
                limit,
                would_use: cpu,
            });
        }
        if let Some(limit) = self.memory_bytes
            && memory > limit
        {
            return Err(BudgetExceeded {
                budget: "memory_bytes",
                limit,
                would_use: memory,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn size(name: &str, cpu: u32, mem: u64) -> Size {
        Size {
            name: name.into(),
            cpu,
            memory_bytes: mem,
            local_disk_bytes: 0,
            machines: 1,
            credits_per_hour: None,
            cost_per_hour: None,
            available: true,
        }
    }

    #[test]
    fn open_default_is_the_single_machine_ladder() -> TestResult {
        let list = SizeList::open_default();
        let names: Vec<&str> = list.all().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["XS", "S", "M", "L", "XL"]);
        let xs = list.get("XS")?;
        assert_eq!(
            (xs.cpu, xs.memory_bytes, xs.local_disk_bytes),
            (4, 16 * GIB, 50 * GB)
        );
        // Each size doubles the one below (C1 option A).
        for pair in list.all().windows(2) {
            assert_eq!(pair[1].cpu, pair[0].cpu * 2);
            assert_eq!(pair[1].memory_bytes, pair[0].memory_bytes * 2);
            assert_eq!(pair[1].local_disk_bytes, pair[0].local_disk_bytes * 2);
        }
        assert!(SizeList::new(list.all().to_vec()).is_ok());
        Ok(())
    }

    #[test]
    fn rates_go_on_the_sizes_they_name_and_an_unknown_name_is_refused() -> TestResult {
        let rates = BTreeMap::from([("M".to_owned(), 120), ("XS".to_owned(), 0)]);
        let list = SizeList::open_default().with_rates(&rates)?;
        assert_eq!(list.get("M")?.cost_per_hour, Some(120));
        assert_eq!(list.get("XS")?.cost_per_hour, Some(0));
        assert_eq!(list.get("S")?.cost_per_hour, None);
        let unknown = BTreeMap::from([("XXL".to_owned(), 1)]);
        assert_eq!(
            SizeList::open_default().with_rates(&unknown),
            Err(SizeError::Unknown("XXL".into()))
        );
        Ok(())
    }

    #[test]
    fn list_validation_refuses_each_rule() -> TestResult {
        assert_eq!(SizeList::new(vec![]), Err(SizeError::Empty));
        let dup = SizeList::new(vec![size("S", 8, 1), size("S", 8, 1)])
            .err()
            .ok_or("expected an error")?;
        assert_eq!(dup, SizeError::DuplicateName("S".into()));
        assert_eq!(dup.to_string(), "size name \"S\" appears twice");
        assert_eq!(dup.error_class(), KRISHIV_COMPUTE_SIZE_INVALID);
        assert_eq!(
            SizeList::new(vec![size(" ", 8, 1)]),
            Err(SizeError::BadName(" ".into()))
        );
        let padded = SizeList::new(vec![size(" XS", 8, 1)])
            .err()
            .ok_or("expected an error")?;
        assert_eq!(padded, SizeError::BadName(" XS".into()));
        assert_eq!(padded.error_class(), KRISHIV_COMPUTE_SIZE_INVALID);
        let mut none = size("S", 8, 1);
        none.machines = 0;
        let err = SizeList::new(vec![none]).err().ok_or("expected an error")?;
        assert_eq!(err, SizeError::NotPositive("S".into()));
        assert!(
            err.to_string()
                .contains("positive cpu, memory_bytes and machines")
        );
        assert_eq!(err.error_class(), KRISHIV_COMPUTE_SIZE_INVALID);
        assert_eq!(
            SizeList::new(vec![size("S", 0, 1)]),
            Err(SizeError::NotPositive("S".into()))
        );
        assert_eq!(
            SizeList::new(vec![size("S", 1, 0)]),
            Err(SizeError::NotPositive("S".into()))
        );
        let mut two = size("C-S", 64, 1);
        two.machines = 2;
        let err = SizeList::new(vec![two]).err().ok_or("expected an error")?;
        assert_eq!(err, SizeError::NeedsDistributedMode("C-S".into()));
        assert!(err.to_string().contains("needs distributed mode"));
        assert_eq!(err.error_class(), KRISHIV_COMPUTE_SIZE_INVALID);
        Ok(())
    }

    #[test]
    fn parses_from_platformd_toml() -> TestResult {
        #[derive(Deserialize)]
        struct Compute {
            sizes: Vec<Size>,
            budget: Budget,
        }
        let text = r#"
            sizes = [
              { name = "small", cpu = 2, memory_bytes = 8589934592, cost_per_hour = 12 },
              { name = "old", cpu = 4, memory_bytes = 1, available = false },
            ]
            budget = { cpu = 6 }
        "#;
        let c: Compute = toml::from_str(text)?;
        let list = SizeList::new(c.sizes)?;
        let small = list.get("small")?;
        assert_eq!(small.machines, 1);
        assert_eq!(small.cost_per_hour, Some(12));
        assert!(small.available);
        assert_eq!(
            c.budget,
            Budget {
                cpu: Some(6),
                memory_bytes: None
            }
        );
        assert!(
            toml::from_str::<Size>("name = \"x\"\ncpu = 1\nmemory_bytes = 1\ngpu = 1").is_err()
        );
        Ok(())
    }

    #[test]
    fn get_and_for_new() -> TestResult {
        let mut old = size("old", 1, 1);
        old.available = false;
        let list = SizeList::new(vec![size("S", 1, 1), old])?;
        assert!(list.for_new("S").is_ok());
        assert_eq!(list.get("old")?.name, "old");
        let na = list.for_new("old").err().ok_or("expected an error")?;
        assert_eq!(na.error_class(), KRISHIV_COMPUTE_SIZE_NOT_ALLOWED);
        assert_eq!(na.to_string(), "compute size \"old\" is not available");
        let unknown = list.for_new("XXL").err().ok_or("expected an error")?;
        assert_eq!(unknown.error_class(), KRISHIV_COMPUTE_SIZE_UNKNOWN);
        assert_eq!(unknown.to_string(), "no compute size \"XXL\"");
        Ok(())
    }

    #[test]
    fn removing_a_used_size_names_the_computes() -> TestResult {
        let list = SizeList::new(vec![size("S", 1, 1)])?;
        assert!(list.check_in_use([("a", "S")]).is_ok());
        let err = list
            .check_in_use([("b", "M"), ("a", "M"), ("c", "S"), ("d", "L")])
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.error_class(), KRISHIV_COMPUTE_SIZE_INVALID);
        assert_eq!(
            err.to_string(),
            "sizes in use are missing from the list: L (computes d) M (computes a, b)"
        );
        Ok(())
    }

    #[test]
    fn budget_counts_running_members_and_the_start() -> TestResult {
        let s = size("S", 8, 32);
        let budget = Budget {
            cpu: Some(16),
            memory_bytes: Some(70),
        };
        assert!(budget.admit([], &s).is_ok());
        assert!(budget.admit([&s], &s).is_ok());
        let over = budget
            .admit([&s, &s], &s)
            .err()
            .ok_or("expected an error")?;
        assert_eq!(
            over,
            BudgetExceeded {
                budget: "cpu",
                limit: 16,
                would_use: 24
            }
        );
        assert_eq!(over.error_class(), KRISHIV_COMPUTE_QUOTA_EXCEEDED);
        assert!(over.to_string().contains("budget cpu is 16"));
        let mem_only = Budget {
            cpu: None,
            memory_bytes: Some(63),
        };
        assert_eq!(
            mem_only
                .admit([&s], &s)
                .err()
                .ok_or("expected an error")?
                .budget,
            "memory_bytes"
        );
        assert!(Budget::default().admit([&s, &s, &s], &s).is_ok());
        Ok(())
    }
}
