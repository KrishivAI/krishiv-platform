-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Fold version 2: Rust 1.100 lower-cases 20 characters that 1.99 left as they were, so every stored key that holds one
-- of them is recomputed. A key that now equals another one breaks its unique index, and the upgrade stops there.
SET lock_timeout = '5s';

DO $$
DECLARE
    old_chars constant text := U&'\A7DD\A7E2\AB6C\AB6D\+01DF40\+01DF48\+01DF4A\+01DF4D\+01DF51\+01DF68'
        '\+01DF6A\+01DF6C\+01DF6E\+01DF72\+01DF74\+01DF76\+01DF78\+01DF7A\+01DF7C\+01DF7E';
    new_chars constant text := U&'\0277\027C\AB4B\AB4C\+01DF41\+01DF49\+01DF4B\+01DF4E\+01DF52\+01DF69'
        '\+01DF6B\+01DF6D\+01DF6F\+01DF73\+01DF75\+01DF77\+01DF79\+01DF7B\+01DF7D\+01DF7F';
    forced regclass[];
    tbl regclass;
    col record;
BEGIN
    -- The owner of the tables is held to the policies too (FORCE) and names no workspace here. It is lifted on every
    -- table read below before the first update, for the rename triggers of lineage read several of them.
    SELECT array_agg(c.oid::regclass) INTO forced
    FROM pg_class c
    WHERE c.relnamespace = 'public'::regnamespace AND c.relforcerowsecurity AND NOT c.relispartition
      AND (c.relname IN ('lineage_views', 'lineage_view_edges')
           OR EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND NOT a.attisdropped
                      AND a.attname IN ('name_key', 'key_norm', 'email_key')));
    FOREACH tbl IN ARRAY coalesce(forced, ARRAY[]::regclass[]) LOOP
        EXECUTE format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', tbl);
    END LOOP;

    -- The keys first, then the names that lineage keeps: a rename trigger finds its readers by the old key.
    FOR col IN
        SELECT c.oid::regclass AS tbl, a.attname
        FROM pg_class c
        JOIN pg_attribute a ON a.attrelid = c.oid AND NOT a.attisdropped
        WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p') AND NOT c.relispartition
          AND (a.attname IN ('name_key', 'key_norm', 'email_key')
               OR (c.relname = 'lineage_view_edges'
                   AND a.attname IN ('source_catalog', 'source_schema', 'source_object')))
        ORDER BY c.relname = 'lineage_view_edges', c.relname, a.attnum
    LOOP
        EXECUTE format('UPDATE %s SET %I = translate(%I, $1, $2) WHERE %I <> translate(%I, $1, $2)',
                       col.tbl, col.attname, col.attname, col.attname, col.attname)
        USING old_chars, new_chars;
    END LOOP;

    FOREACH tbl IN ARRAY coalesce(forced, ARRAY[]::regclass[]) LOOP
        EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', tbl);
    END LOOP;
END
$$;

UPDATE install_settings SET value = '2' WHERE key = 'catalog.fold_version';
