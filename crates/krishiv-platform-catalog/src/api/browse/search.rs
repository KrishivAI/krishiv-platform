// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /search?q=`: the visible catalogs, schemas and objects whose name holds a text (the access rules are in
//! [`super::super::routes`]).
//!
//! **What matches.** The last dotted part of `q` lies in the securable's own name and each part before it in the name
//! of the schema or catalog that holds it, compared as names are ([`name_key`]). `sales.` is everything one level under
//! the schemas and catalogs that match `sales`. Comments, columns and the tables of an external database that the
//! catalog holds no row of are not searched. The aliases of names (`me`, `workspace`) do not apply: a part of a name
//! is not a name.
//!
//! **Hidden means absent**, also in what the answer says about itself. The rows are read in the answer's order until
//! the page is full and one more visible match is found, however many hidden ones lie between: `more` says only that
//! there is another match the caller may see. A read that gave up after a number of rows would tell that hidden names
//! match. No visible match is an empty list, the same as no match.

use futures_util::TryStreamExt;
use krishiv_platform_api::Caller;
use krishiv_platform_store::StoreError;
use krishiv_platform_types::ApiError;
use serde::Deserialize;
use uuid::Uuid;

use super::super::routes;
use super::super::trash_gate::Need;
use super::super::wire::{LookupItem, SearchAnswer};
use super::{BrowseRoutes, Row, Stop, parts, refused, size_of};
use crate::names::name_key;

/// The most characters of `q`: more than three quoted names of the longest length.
const LONGEST: usize = 1_024;

/// The live securables whose name holds `$1`, in a schema or catalog whose name holds `$2`, in a catalog whose name
/// holds `$3`, of `$4` dotted parts and the kind `$5`: the exact name first, then the names that start with it. The
/// tenant is the transaction's.
const FOUND: &str = "\
    SELECT kind, id, name_key, NULL::text AS comment, 0::bigint AS version, 0::bigint AS created_at, \
           0::bigint AS updated_at, NULL::uuid AS personal_of, '{}' AS details, NULL::text AS secured, \
           c_id, c_owner, c_name, c_kind, s_id, s_owner, s_name, o_owner, o_name \
    FROM (SELECT c.kind, c.id, c.name_key, \
                 c.id AS c_id, c.owner_id AS c_owner, c.name AS c_name, c.kind AS c_kind, \
                 NULL::uuid AS s_id, NULL::uuid AS s_owner, NULL::text AS s_name, \
                 NULL::uuid AS o_owner, NULL::text AS o_name \
          FROM catalogs c \
          WHERE c.deleted_at IS NULL \
            AND $4::int = 1 AND position($1::text IN c.name_key) > 0 \
            AND ($5::text IS NULL OR $5 = 'catalog') \
          UNION ALL \
          SELECT 'schema', s.id, s.name_key, c.id, c.owner_id, c.name, c.kind, s.id, s.owner_id, s.name, \
                 NULL::uuid, NULL::text \
          FROM schemas s \
          JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
          WHERE s.deleted_at IS NULL AND c.deleted_at IS NULL AND NOT starts_with(s.name_key, '__') \
            AND $4 <= 2 AND position($1 IN s.name_key) > 0 AND position($2::text IN c.name_key) > 0 \
            AND ($5 IS NULL OR $5 = 'schema') \
          UNION ALL \
          SELECT o.kind, o.id, o.name_key, c.id, c.owner_id, c.name, c.kind, s.id, s.owner_id, s.name, \
                 o.owner_id, o.name \
          FROM objects o \
          JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
          JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
          WHERE o.deleted_at IS NULL AND o.state = 'live' AND s.deleted_at IS NULL AND c.deleted_at IS NULL \
            AND NOT starts_with(o.name_key, '__') AND NOT starts_with(s.name_key, '__') \
            AND position($1 IN o.name_key) > 0 AND position($2 IN s.name_key) > 0 \
            AND position($3::text IN c.name_key) > 0 \
            AND ($5 IS NULL OR $5 = o.kind)) found \
    ORDER BY CASE WHEN name_key = $1 THEN 0 WHEN starts_with(name_key, $1) THEN 1 ELSE 2 END, \
             name_key COLLATE \"C\", id";

/// `?q=&kind=&page_size=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchQuery {
    q: String,
    kind: Option<String>,
    page_size: Option<u32>,
}

/// The keys a search compares, the last part first.
#[derive(Debug, PartialEq, Eq)]
struct Wanted {
    keys: [String; 3],
    count: i32,
}

/// `q` read as one to three dotted parts. It is typed letter by letter, so what is not a dotted name yet is no
/// mistake: a part may be empty, though not every one, and a backquote that is not closed is left out.
fn wanted(q: &str) -> Result<Wanted, ApiError> {
    let q = q.trim();
    if q.chars().count() > LONGEST {
        return Err(refused("q", "is too long"));
    }
    if q.contains('\0') {
        return Err(refused("q", "holds a character that no name has"));
    }
    let whole = match q.strip_suffix('.') {
        Some(parents) => parts(parents).map(|mut parents| {
            parents.push(String::new());
            parents
        }),
        None => parts(q),
    };
    let read = whole.unwrap_or_else(|| {
        q.split('.')
            .map(|part| part.replace('`', ""))
            .collect::<Vec<_>>()
    });
    if read.iter().all(String::is_empty) {
        return Err(refused("q", "is empty"));
    }
    let mut keys = <[String; 3]>::default();
    let mut count = 0;
    for part in read.iter().rev() {
        let key = usize::try_from(count).ok().and_then(|at| keys.get_mut(at));
        *key.ok_or_else(|| refused("q", "has more than three dotted parts"))? = name_key(part);
        count += 1;
    }
    Ok(Wanted { keys, count })
}

impl BrowseRoutes {
    pub(super) async fn search(
        &self,
        caller: &Caller,
        workspace: Uuid,
        query: &SearchQuery,
    ) -> Result<SearchAnswer, Stop> {
        if let Some(kind) = &query.kind
            && !routes::LOOKUP_KINDS.contains(&kind.as_str())
        {
            return Err(refused("kind", "is not a kind of the catalog").into());
        }
        let size = size_of(query.page_size)?;
        let Wanted { keys, count } = wanted(&query.q)?;
        let [own, parent, grandparent] = &keys;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let (mut items, mut more) = (Vec::new(), false);
        {
            let mut found = sqlx::query_as::<_, Row>(FOUND)
                .bind(own)
                .bind(parent)
                .bind(grandparent)
                .bind(count)
                .bind(query.kind.as_deref())
                .fetch(&mut *tx);
            while let Some(row) = found.try_next().await.map_err(StoreError::from)? {
                if !row.may(rights.as_ref(), Need::See)? {
                    continue;
                }
                if items.len() == size {
                    more = true;
                    break;
                }
                items.push(LookupItem {
                    id: row.id.to_string(),
                    kind: row.kind()?,
                    full_name: row.full_name(),
                });
            }
        }
        tx.commit().await?;
        Ok(SearchAnswer { items, more })
    }
}

#[cfg(test)]
mod tests {
    use super::wanted;

    #[test]
    fn a_search_reads_what_is_typed_so_far() {
        for (q, keys, count) in [
            ("Ord", ["ord", "", ""], 1),
            ("  ord ", ["ord", "", ""], 1),
            ("sales.ORD", ["ord", "sales", ""], 2),
            ("main.sales.ord", ["ord", "sales", "main"], 3),
            ("sales.", ["", "sales", ""], 2),
            ("main.sales.", ["", "sales", "main"], 3),
            (".ord", ["ord", "", ""], 2),
            ("main..ord", ["ord", "", "main"], 3),
            ("`a.b", ["b", "a", ""], 2),
            ("`a.b`", ["a.b", "", ""], 1),
            ("`a.b`.", ["", "a.b", ""], 2),
            ("a%_b", ["a%_b", "", ""], 1),
        ] {
            let read = wanted(q).ok();
            assert_eq!(
                read.as_ref()
                    .map(|w| (w.keys.each_ref().map(String::as_str), w.count)),
                Some((keys, count)),
                "{q}"
            );
        }
    }

    #[test]
    fn a_search_for_nothing_or_past_an_object_is_refused() {
        let long = "a".repeat(1_025);
        for q in ["", "  ", ".", "..", "`", "a.b.c.d", "a.b.c.", "a\0b", &long] {
            assert!(wanted(q).is_err(), "{q}");
        }
    }
}
