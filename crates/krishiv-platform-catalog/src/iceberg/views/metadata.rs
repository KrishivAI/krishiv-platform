// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A view's metadata (the Iceberg view specification, format version 1), and the changes a `replaceView` makes to it.
//! Nothing here reads or writes: the row is [`super::store`]'s.
//!
//! **Ids.** The server gives them, and they only grow: a new version gets the highest id of the view plus one, a new
//! schema likewise, and one equal to a stored one keeps the stored id. The id a client sent stands for the id it was
//! given for the rest of the request. A client that sends a *different* version under an id the view has already used
//! made its change from older metadata, so it is refused with a `409` and reads the view again.
//!
//! **Bounds.** One text per dialect in a version, [`TEXT_LIMIT`] per text, [`METADATA_LIMIT`] for the whole, and
//! [`KEPT_VERSIONS`] versions with the schemas they use; the oldest versions beyond that go, never the current one.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::iceberg::error::IcebergError;

/// The bytes one text of a view may have.
pub const TEXT_LIMIT: usize = 256 * 1024;

/// The bytes a view's whole metadata may have, as JSON.
pub const METADATA_LIMIT: usize = 1024 * 1024;

/// The versions a view keeps (`version.history.num-entries` lowers it).
pub const KEPT_VERSIONS: usize = 10;

/// The entries a view's version log keeps: going back and forth between two versions adds one each time.
const KEPT_LOG: usize = 100;

const FORMAT_VERSION: i64 = 1;

/// The property that lowers [`KEPT_VERSIONS`].
const HISTORY: &str = "version.history.num-entries";

/// The property that names whose rights the text runs with; the column `views.security` follows it.
const SECURITY: &str = "security";

/// The property in which Spark keeps the names of the text's own columns. It decides which of them the view's columns
/// are, so it changes what the text returns.
const QUERY_COLUMNS: &str = "spark.query-column-names";

/// Whose rights a view's text runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// The owner's.
    Definer,
    /// The reader's.
    Invoker,
}

impl Security {
    /// The value of `views.security`, and of the property.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Definer => "definer",
            Self::Invoker => "invoker",
        }
    }

    /// What `value` names.
    #[must_use]
    pub fn of(value: &str) -> Option<Self> {
        [Self::Definer, Self::Invoker]
            .into_iter()
            .find(|s| s.as_str() == value)
    }

    fn asked(properties: &BTreeMap<String, String>) -> Result<Option<Self>, IcebergError> {
        properties
            .get(SECURITY)
            .map(|value| {
                Self::of(value).ok_or_else(|| {
                    bad("a view's property `security` is `definer` or `invoker`".to_owned())
                })
            })
            .transpose()
    }
}

/// One text of a view version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Representation {
    /// `sql`, the specification's only type.
    #[serde(rename = "type")]
    pub kind: String,
    /// The text.
    pub sql: String,
    /// The SQL dialect the text is in.
    pub dialect: String,
}

/// One version of a view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ViewVersion {
    /// The version's id.
    #[serde(default = "first_version")]
    pub version_id: i64,
    /// When the client made it, in ms since 1970.
    pub timestamp_ms: i64,
    /// The schema the text returns; in a request, -1 is the one the request added last.
    pub schema_id: i64,
    /// What made the version (`engine-name`, `engine-version`).
    #[serde(default)]
    pub summary: BTreeMap<String, String>,
    /// The texts, one per dialect.
    pub representations: Vec<Representation>,
    /// The catalog of the names without one in the texts; absent: the view's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_catalog: Option<String>,
    /// The namespace of the names without one in the texts.
    pub default_namespace: Vec<String>,
}

const fn first_version() -> i64 {
    1
}

impl ViewVersion {
    /// Whether `other` says the same, whatever its id and time.
    fn same(&self, other: &Self) -> bool {
        self.schema_id == other.schema_id
            && self.summary == other.summary
            && self.representations == other.representations
            && self.default_catalog == other.default_catalog
            && self.default_namespace == other.default_namespace
    }

    fn check(&self) -> Result<(), IcebergError> {
        if self.representations.is_empty() {
            return Err(bad("a view version has at least one text".to_owned()));
        }
        let mut dialects = BTreeSet::new();
        for text in &self.representations {
            if text.kind != "sql" {
                return Err(bad("a view's representation has the type `sql`".to_owned()));
            }
            if text.dialect.is_empty() || !dialects.insert(text.dialect.to_lowercase()) {
                return Err(bad(
                    "a view version names a dialect for each text, and each dialect once"
                        .to_owned(),
                ));
            }
            if text.sql.len() > TEXT_LIMIT {
                return Err(bad(format!("a view's text has at most {TEXT_LIMIT} bytes")));
            }
        }
        Ok(())
    }
}

/// When a version became the current one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct LogEntry {
    /// The version.
    pub version_id: i64,
    /// When, in ms since 1970, by the server's clock.
    pub timestamp_ms: i64,
}

/// A view's metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ViewMetadata {
    /// The view's id in Iceberg, given at its create.
    pub view_uuid: Uuid,
    /// 1.
    pub format_version: i64,
    /// The view's folder. Nothing is stored there.
    pub location: String,
    /// The version in force.
    pub current_version_id: i64,
    /// The versions kept.
    pub versions: Vec<ViewVersion>,
    /// Which versions were in force, oldest first.
    pub version_log: Vec<LogEntry>,
    /// The schemas of the versions.
    pub schemas: Vec<Map<String, Value>>,
    /// The properties.
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// `createView`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct CreateViewRequest {
    /// The view's name.
    pub name: String,
    /// The folder the client asks for: absent, or the one the server gives.
    #[serde(default)]
    pub location: Option<String>,
    /// The schema the texts return.
    pub schema: Map<String, Value>,
    /// The first version.
    pub view_version: ViewVersion,
    /// The properties.
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// `replaceView`. The path names the view; an `identifier` in the body is not read.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct CommitViewRequest {
    /// What must hold for the change to be made.
    #[serde(default)]
    pub requirements: Vec<ViewRequirement>,
    /// The changes, in order.
    pub updates: Vec<ViewUpdate>,
}

/// What a client says of the view it changes. An unknown one is refused, never skipped.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type")]
pub enum ViewRequirement {
    /// The view is still the one the client read.
    #[serde(rename = "assert-view-uuid")]
    Uuid {
        /// Its `view-uuid`.
        uuid: Uuid,
    },
}

/// One change of a view. An unknown one is refused, never skipped.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum ViewUpdate {
    /// Only to the view's own id.
    AssignUuid {
        /// The id.
        uuid: Uuid,
    },
    /// Only to 1.
    UpgradeFormatVersion {
        /// The format version.
        #[serde(rename = "format-version")]
        format_version: i64,
    },
    /// Adds a schema.
    AddSchema {
        /// The schema.
        schema: Map<String, Value>,
    },
    /// Only to the view's own folder.
    SetLocation {
        /// The folder.
        location: String,
    },
    /// Sets properties.
    SetProperties {
        /// Their new values.
        updates: BTreeMap<String, String>,
    },
    /// Removes properties.
    RemoveProperties {
        /// Their keys.
        removals: Vec<String>,
    },
    /// Adds a version.
    AddViewVersion {
        /// The version.
        #[serde(rename = "view-version")]
        view_version: ViewVersion,
    },
    /// Puts a version in force.
    SetCurrentViewVersion {
        /// Its id; -1 is the version the request added last.
        #[serde(rename = "view-version-id")]
        view_version_id: i64,
    },
}

/// What a `replaceView` makes of a view.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// The new metadata.
    pub metadata: ViewMetadata,
    /// Whose rights the text runs with now.
    pub security: Security,
    /// What of it only the view's owner may change.
    pub owner_only: Option<&'static str>,
}

fn bad(why: String) -> IcebergError {
    IcebergError::BadRequest(why)
}

impl ViewMetadata {
    /// The metadata of a new view in `location`, and whose rights it runs with: its owner's, unless the create's
    /// property `security` says otherwise.
    ///
    /// # Errors
    /// [`IcebergError::BadRequest`] when the request breaks the specification or a bound of the module.
    pub fn new(
        request: CreateViewRequest,
        view_uuid: Uuid,
        location: String,
        now_ms: i64,
    ) -> Result<(Self, Security), IcebergError> {
        let security = Security::asked(&request.properties)?.unwrap_or(Security::Definer);
        let schema = schema_as(request.schema, 0)?;
        let version = ViewVersion {
            version_id: first_version(),
            schema_id: 0,
            ..request.view_version
        };
        version.check()?;
        let made = Self {
            view_uuid,
            format_version: FORMAT_VERSION,
            location,
            current_version_id: version.version_id,
            version_log: vec![LogEntry {
                version_id: version.version_id,
                timestamp_ms: now_ms,
            }],
            versions: vec![version],
            schemas: vec![schema],
            properties: request.properties,
        };
        kept_versions(&made.properties)?;
        made.check()?;
        Ok((made, security))
    }

    /// What `request` makes of this view, whose text runs with the rights of `security`.
    ///
    /// # Errors
    /// [`IcebergError::ViewChanged`] when the client's view is not this one or an older state of it;
    /// [`IcebergError::ManagedLocation`] for another folder; [`IcebergError::BadRequest`] when the request breaks the
    /// specification or a bound of the module.
    pub fn changed(
        &self,
        security: Security,
        request: CommitViewRequest,
        now_ms: i64,
    ) -> Result<Change, IcebergError> {
        for ViewRequirement::Uuid { uuid } in &request.requirements {
            if *uuid != self.view_uuid {
                return Err(IcebergError::ViewChanged(
                    "the view is another one than the client read".to_owned(),
                ));
            }
        }
        let mut edit = Edit::of(self);
        for update in request.updates {
            edit.apply(update, now_ms)?;
        }
        let asked = Security::asked(&edit.to.properties)?;
        let mut to = edit.to;
        let new_security = if to.properties.get(SECURITY) == self.properties.get(SECURITY) {
            security
        } else {
            asked.unwrap_or(Security::Definer)
        };
        let owner_only = if new_security != security {
            Some("whose rights its text runs with")
        } else if security == Security::Definer {
            self.text_change(&to)
        } else {
            None
        };
        to.prune(kept_versions(&to.properties)?);
        to.check()?;
        Ok(Change {
            metadata: to,
            security: new_security,
            owner_only,
        })
    }

    /// What `to` changes of what the text does. A version that is only added counts: it is there to be put in force.
    fn text_change(&self, to: &Self) -> Option<&'static str> {
        if to.current_version_id != self.current_version_id || to.versions != self.versions {
            Some(
                "its versions: the text, the default catalog and namespace, and which version is current",
            )
        } else if to.properties.get(QUERY_COLUMNS) != self.properties.get(QUERY_COLUMNS) {
            Some("the property `spark.query-column-names`")
        } else {
            None
        }
    }

    /// The version in force.
    #[must_use]
    pub fn current(&self) -> Option<&ViewVersion> {
        self.versions
            .iter()
            .find(|v| v.version_id == self.current_version_id)
    }

    /// The texts in force by dialect, in lower case.
    #[must_use]
    pub fn dialects(&self) -> BTreeMap<String, &str> {
        self.current()
            .into_iter()
            .flat_map(|v| &v.representations)
            .map(|r| (r.dialect.to_lowercase(), r.sql.as_str()))
            .collect()
    }

    /// The schema of the version in force.
    #[must_use]
    pub fn schema(&self) -> Option<&Map<String, Value>> {
        let current = self.current()?;
        self.schemas
            .iter()
            .find(|s| schema_id(s) == Some(current.schema_id))
    }

    fn highest_version(&self) -> i64 {
        self.versions
            .iter()
            .map(|v| v.version_id)
            .max()
            .unwrap_or(0)
    }

    /// Keeps the `kept` newest versions and the current one, and the schemas they use. The log starts after its last
    /// entry of a version that went, as Iceberg's own metadata does.
    fn prune(&mut self, kept: usize) {
        let mut ids: Vec<i64> = self.versions.iter().map(|v| v.version_id).collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids.truncate(kept);
        ids.push(self.current_version_id);
        self.versions.retain(|v| ids.contains(&v.version_id));
        let used: BTreeSet<i64> = self.versions.iter().map(|v| v.schema_id).collect();
        self.schemas
            .retain(|s| schema_id(s).is_some_and(|id| used.contains(&id)));
        let gone = self
            .version_log
            .iter()
            .rposition(|e| !ids.contains(&e.version_id))
            .map_or(0, |last| last + 1);
        let start = gone.max(self.version_log.len().saturating_sub(KEPT_LOG));
        self.version_log.drain(..start);
    }

    /// The bounds of the whole: no U+0000, which the database does not store, and [`METADATA_LIMIT`].
    fn check(&self) -> Result<(), IcebergError> {
        let value = serde_json::to_value(self).map_err(|e| bad(e.to_string()))?;
        if has_nul(&value) {
            return Err(bad(
                "a view's texts, names and properties hold no U+0000".to_owned()
            ));
        }
        if value.to_string().len() > METADATA_LIMIT {
            return Err(bad(format!(
                "a view's metadata has at most {METADATA_LIMIT} bytes; the property `{HISTORY}` keeps fewer versions"
            )));
        }
        Ok(())
    }
}

/// A view's metadata while a request changes it, with what the request's own ids stand for.
struct Edit {
    to: ViewMetadata,
    /// The highest id before the request.
    before: i64,
    schemas: BTreeMap<i64, i64>,
    last_schema: Option<i64>,
    /// Each version the request added, as it sent it (with its schema's real id), and the id it got.
    versions: BTreeMap<i64, (ViewVersion, i64)>,
    last_version: Option<i64>,
}

impl Edit {
    fn of(from: &ViewMetadata) -> Self {
        Self {
            to: from.clone(),
            before: from.highest_version(),
            schemas: BTreeMap::new(),
            last_schema: None,
            versions: BTreeMap::new(),
            last_version: None,
        }
    }

    fn apply(&mut self, update: ViewUpdate, now_ms: i64) -> Result<(), IcebergError> {
        match update {
            ViewUpdate::AssignUuid { uuid } if uuid != self.to.view_uuid => {
                Err(bad("a view keeps its `view-uuid`".to_owned()))
            }
            ViewUpdate::UpgradeFormatVersion { format_version }
                if format_version != FORMAT_VERSION =>
            {
                Err(bad(format!(
                    "a view has the format version {FORMAT_VERSION}"
                )))
            }
            ViewUpdate::AssignUuid { .. } | ViewUpdate::UpgradeFormatVersion { .. } => Ok(()),
            ViewUpdate::SetLocation { location } => own_location(&location, &self.to.location),
            ViewUpdate::SetProperties { updates } => {
                self.to.properties.extend(updates);
                Ok(())
            }
            ViewUpdate::RemoveProperties { removals } => {
                for key in &removals {
                    self.to.properties.remove(key);
                }
                Ok(())
            }
            ViewUpdate::AddSchema { schema } => self.add_schema(schema),
            ViewUpdate::AddViewVersion { view_version } => self.add_version(view_version),
            ViewUpdate::SetCurrentViewVersion { view_version_id } => {
                self.set_current(view_version_id, now_ms)
            }
        }
    }

    fn add_schema(&mut self, schema: Map<String, Value>) -> Result<(), IcebergError> {
        let sent = schema_id(&schema);
        let next = self
            .to
            .schemas
            .iter()
            .filter_map(schema_id)
            .max()
            .map_or(0, |id| id + 1);
        let schema = schema_as(schema, next)?;
        let known = self
            .to
            .schemas
            .iter()
            .find(|s| same_schema(s, &schema))
            .and_then(schema_id);
        let id = known.unwrap_or_else(|| {
            self.to.schemas.push(schema);
            next
        });
        if let Some(sent) = sent {
            self.schemas.insert(sent, id);
        }
        self.last_schema = Some(id);
        Ok(())
    }

    fn add_version(&mut self, mut version: ViewVersion) -> Result<(), IcebergError> {
        version.check()?;
        version.schema_id = self.schema_of(version.schema_id)?;
        let sent = version.version_id;
        if let Some((earlier, _)) = self.versions.get(&sent)
            && !earlier.same(&version)
        {
            return Err(bad(format!(
                "the request adds two versions with the id {sent}"
            )));
        }
        let known = self
            .to
            .versions
            .iter()
            .find(|v| v.same(&version))
            .map(|v| v.version_id);
        let id = match known {
            Some(id) => id,
            None if sent <= self.before => {
                return Err(IcebergError::ViewChanged(format!(
                    "the view already has a version {sent}: read it again"
                )));
            }
            None => {
                let id = self.to.highest_version() + 1;
                self.to.versions.push(ViewVersion {
                    version_id: id,
                    ..version.clone()
                });
                id
            }
        };
        self.versions.insert(sent, (version, id));
        self.last_version = Some(id);
        Ok(())
    }

    fn schema_of(&self, sent: i64) -> Result<i64, IcebergError> {
        if sent == -1 {
            return self.last_schema.ok_or_else(|| {
                bad("the schema -1 is the last one the request adds; it adds none".to_owned())
            });
        }
        if let Some(id) = self.schemas.get(&sent) {
            return Ok(*id);
        }
        if self.to.schemas.iter().any(|s| schema_id(s) == Some(sent)) {
            return Ok(sent);
        }
        Err(bad(format!("the view has no schema {sent}")))
    }

    fn set_current(&mut self, sent: i64, now_ms: i64) -> Result<(), IcebergError> {
        let id = if sent == -1 {
            self.last_version.ok_or_else(|| {
                bad("the version -1 is the last one the request adds; it adds none".to_owned())
            })?
        } else if let Some((_, id)) = self.versions.get(&sent) {
            *id
        } else if self.to.versions.iter().any(|v| v.version_id == sent) {
            sent
        } else {
            return Err(bad(format!("the view has no version {sent}")));
        };
        if id != self.to.current_version_id {
            self.to.current_version_id = id;
            self.to.version_log.push(LogEntry {
                version_id: id,
                timestamp_ms: now_ms,
            });
        }
        Ok(())
    }
}

/// Refuses a folder other than `ours`; a client may end it with `/`.
///
/// # Errors
/// [`IcebergError::ManagedLocation`].
pub fn own_location(asked: &str, ours: &str) -> Result<(), IcebergError> {
    if asked.trim_end_matches('/') == ours {
        Ok(())
    } else {
        Err(IcebergError::ManagedLocation(ours.to_owned()))
    }
}

/// How many versions the properties keep.
fn kept_versions(properties: &BTreeMap<String, String>) -> Result<usize, IcebergError> {
    let Some(value) = properties.get(HISTORY) else {
        return Ok(KEPT_VERSIONS);
    };
    value
        .parse()
        .ok()
        .filter(|kept| (1..=KEPT_VERSIONS).contains(kept))
        .ok_or_else(|| {
            bad(format!(
                "a view's property `{HISTORY}` is a number from 1 to {KEPT_VERSIONS}"
            ))
        })
}

fn schema_id(schema: &Map<String, Value>) -> Option<i64> {
    schema.get("schema-id").and_then(Value::as_i64)
}

/// `schema` with the id `id`.
fn schema_as(mut schema: Map<String, Value>, id: i64) -> Result<Map<String, Value>, IcebergError> {
    let is_struct = schema.get("type").and_then(Value::as_str) == Some("struct");
    if !is_struct || !schema.get("fields").is_some_and(Value::is_array) {
        return Err(bad(
            "a view's schema has the type `struct` and a list of `fields`".to_owned(),
        ));
    }
    schema.insert("schema-id".to_owned(), id.into());
    Ok(schema)
}

/// Whether two schemas say the same, whatever their ids.
fn same_schema(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let fields = |s: &Map<String, Value>| {
        let mut s = s.clone();
        s.remove("schema-id");
        s
    };
    fields(a) == fields(b)
}

fn has_nul(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('\0'),
        Value::Array(items) => items.iter().any(has_nul),
        Value::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || has_nul(v)),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const HOME: &str = "s3://b/v/1";

    fn version(id: i64, sql: &str) -> Value {
        json!({
            "version-id": id, "timestamp-ms": 5, "schema-id": 0, "summary": {},
            "representations": [{"type": "sql", "sql": sql, "dialect": "spark"}],
            "default-namespace": ["n"],
        })
    }

    fn schema(column: &str) -> Value {
        json!({"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": column, "required": false, "type": "int"},
        ]})
    }

    fn made(properties: Value) -> Result<(ViewMetadata, Security), Box<dyn std::error::Error>> {
        let request = serde_json::from_value(json!({
            "name": "v", "schema": schema("a"), "view-version": version(1, "SELECT 1"), "properties": properties,
        }))?;
        Ok(ViewMetadata::new(request, Uuid::nil(), HOME.to_owned(), 7)?)
    }

    fn change(
        from: &ViewMetadata,
        updates: Value,
    ) -> Result<Result<Change, IcebergError>, serde_json::Error> {
        let request = serde_json::from_value(json!({ "updates": updates }))?;
        Ok(from.changed(Security::Definer, request, 9))
    }

    fn add(id: i64, sql: &str) -> Value {
        json!([
            {"action": "add-view-version", "view-version": version(id, sql)},
            {"action": "set-current-view-version", "view-version-id": -1},
        ])
    }

    #[test]
    fn a_new_version_gets_the_next_id_and_an_equal_one_keeps_its_own() -> TestResult {
        let (one, security) = made(json!({}))?;
        assert_eq!(security, Security::Definer);
        let two = change(&one, add(7, "SELECT 2"))??;
        assert_eq!(two.metadata.current_version_id, 2);
        assert_eq!(two.metadata.dialects().get("spark"), Some(&"SELECT 2"));
        assert!(two.owner_only.is_some());
        let back = change(&two.metadata, add(3, "SELECT 1"))??;
        assert_eq!(back.metadata.current_version_id, 1);
        assert_eq!(back.metadata.versions.len(), 2);
        let log: Vec<i64> = back
            .metadata
            .version_log
            .iter()
            .map(|e| e.version_id)
            .collect();
        assert_eq!(log, [1, 2, 1]);
        assert!(back.owner_only.is_some(), "going back changes the text");
        Ok(())
    }

    #[test]
    fn a_change_made_from_older_metadata_is_a_conflict() -> TestResult {
        let (one, _) = made(json!({}))?;
        let two = change(&one, add(2, "SELECT 2"))??.metadata;
        let lost = change(&two, add(2, "SELECT 3"))?;
        assert!(
            matches!(lost, Err(IcebergError::ViewChanged(_))),
            "{lost:?}"
        );
        let request = serde_json::from_value(json!({
            "requirements": [{"type": "assert-view-uuid", "uuid": Uuid::max()}], "updates": [],
        }))?;
        let other = two.changed(Security::Definer, request, 9);
        assert!(
            matches!(other, Err(IcebergError::ViewChanged(_))),
            "{other:?}"
        );
        Ok(())
    }

    #[test]
    fn a_schema_goes_with_the_version_that_names_it() -> TestResult {
        let (one, _) = made(json!({}))?;
        let two = change(
            &one,
            json!([
                {"action": "add-schema", "schema": schema("b")},
                {"action": "add-view-version", "view-version": version(2, "SELECT 2")},
                {"action": "set-current-view-version", "view-version-id": 2},
            ]),
        )??
        .metadata;
        assert_eq!(two.schema().and_then(schema_id), Some(1));
        assert_eq!(two.schemas.len(), 2);
        let unused = change(
            &one,
            json!([{"action": "add-schema", "schema": schema("c")}]),
        )??;
        assert_eq!(unused.metadata, one, "a schema no version uses is not kept");
        Ok(())
    }

    #[test]
    fn only_the_owner_changes_what_a_definer_view_does() -> TestResult {
        let (one, _) = made(json!({}))?;
        let set =
            |key: &str, value: &str| json!([{"action": "set-properties", "updates": {key: value}}]);
        assert_eq!(change(&one, set("comment", "x"))??.owner_only, None);
        assert!(change(&one, set(QUERY_COLUMNS, "b"))??.owner_only.is_some());
        let invoker = change(&one, set(SECURITY, "invoker"))??;
        assert_eq!(invoker.security, Security::Invoker);
        assert!(invoker.owner_only.is_some());
        let only_added =
            json!([{"action": "add-view-version", "view-version": version(2, "SELECT 2")}]);
        assert!(change(&one, only_added)??.owner_only.is_some());
        let mut moved = version(2, "SELECT 1");
        moved["default-namespace"] = json!(["other"]);
        let moved = json!([
            {"action": "add-view-version", "view-version": moved},
            {"action": "set-current-view-version", "view-version-id": -1},
        ]);
        assert!(change(&one, moved)??.owner_only.is_some());

        let of_reader = |updates| -> Result<Change, Box<dyn std::error::Error>> {
            let request = serde_json::from_value(json!({ "updates": updates }))?;
            Ok(invoker.metadata.changed(Security::Invoker, request, 9)?)
        };
        assert_eq!(of_reader(add(2, "SELECT 2"))?.owner_only, None);
        let removed = of_reader(json!([{"action": "remove-properties", "removals": [SECURITY]}]))?;
        assert_eq!(removed.security, Security::Definer);
        assert!(removed.owner_only.is_some());
        Ok(())
    }

    #[test]
    fn the_newest_versions_and_the_current_one_are_kept() -> TestResult {
        let mut view = made(json!({HISTORY: "2"}))?.0;
        for id in 2..=4 {
            let one = json!([{"action": "add-view-version", "view-version": version(id, &format!("SELECT {id}"))}]);
            view = change(&view, one)??.metadata;
        }
        let ids: Vec<i64> = view.versions.iter().map(|v| v.version_id).collect();
        assert_eq!(ids, [1, 3, 4]);
        let view = change(
            &view,
            json!([{"action": "set-current-view-version", "view-version-id": 4}]),
        )??;
        assert_eq!(view.metadata.versions.len(), 2);
        assert_eq!(
            view.metadata.version_log.len(),
            1,
            "the log names no version that went"
        );
        Ok(())
    }

    #[test]
    fn what_breaks_the_specification_or_a_bound_is_refused() -> TestResult {
        let (one, _) = made(json!({}))?;
        let with = |key: &str, value: Value| {
            let mut v = version(2, "SELECT 2");
            v[key] = value;
            json!([{"action": "add-view-version", "view-version": v}])
        };
        let text = |kind: &str, sql: &str, dialect: &str| json!({"type": kind, "sql": sql, "dialect": dialect});
        let set =
            |key: &str, value: &str| json!([{"action": "set-properties", "updates": {key: value}}]);
        let twice = json!([
            {"action": "add-view-version", "view-version": version(2, "SELECT 2")},
            {"action": "add-view-version", "view-version": version(2, "SELECT 3")},
        ]);
        let cases = [
            twice,
            with("representations", json!([])),
            with(
                "representations",
                json!([text("sql", "x", "spark"), text("sql", "y", "Spark")]),
            ),
            with("representations", json!([text("sql", "x", "")])),
            with("representations", json!([text("other", "x", "spark")])),
            with(
                "representations",
                json!([text("sql", &"x".repeat(TEXT_LIMIT + 1), "spark")]),
            ),
            with("representations", json!([text("sql", "a\0b", "spark")])),
            with("schema-id", json!(9)),
            with("schema-id", json!(-1)),
            json!([{"action": "set-current-view-version", "view-version-id": 9}]),
            json!([{"action": "set-current-view-version", "view-version-id": -1}]),
            json!([{"action": "add-schema", "schema": {"type": "int"}}]),
            json!([{"action": "assign-uuid", "uuid": Uuid::max()}]),
            json!([{"action": "upgrade-format-version", "format-version": 2}]),
            set(HISTORY, "0"),
            set(HISTORY, "11"),
            set(SECURITY, "DEFINER"),
            set("k", &"x".repeat(METADATA_LIMIT)),
        ];
        for case in cases {
            let shown: String = case.to_string().chars().take(120).collect();
            let answer = change(&one, case)?;
            assert!(
                matches!(answer, Err(IcebergError::BadRequest(_))),
                "{shown}: {answer:?}"
            );
        }
        let moved = change(
            &one,
            json!([{"action": "set-location", "location": "s3://b/x"}]),
        )?;
        assert!(
            matches!(moved, Err(IcebergError::ManagedLocation(_))),
            "{moved:?}"
        );
        let own = change(
            &one,
            json!([{"action": "set-location", "location": format!("{HOME}/")}]),
        )??;
        assert_eq!(own.metadata, one);
        assert!(change(&one, json!([{"action": "no-such-update"}])).is_err());
        Ok(())
    }
}
