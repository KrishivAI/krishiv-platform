-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- Fold version 2: Rust 1.100 lower-cases 20 characters that 1.99 left as they were, so every stored key that holds one
-- of them is recomputed. A key that now equals another one breaks its unique index, and the upgrade stops there.
--
-- It also changes which neighbours make a capital sigma lower-case to its final form, for the 199 characters below.
-- Which sigma a new key holds depends on the name as it was typed, which SQL cannot fold, so the upgrade stops at a
-- key that holds a sigma and one of them: rename or remove the object on the old release, then upgrade.
--
-- Renaming lineage's source names fires its triggers, which may mark a view of an affected name as unsure.
SET lock_timeout = '5s';

DO $$
DECLARE
    old_chars constant text := U&'\A7DD\A7E2\AB6C\AB6D\+01DF40\+01DF48\+01DF4A\+01DF4D\+01DF51\+01DF68'
        '\+01DF6A\+01DF6C\+01DF6E\+01DF72\+01DF74\+01DF76\+01DF78\+01DF7A\+01DF7C\+01DF7E';
    new_chars constant text := U&'\0277\027C\AB4B\AB4C\+01DF41\+01DF49\+01DF4B\+01DF4E\+01DF52\+01DF69'
        '\+01DF6B\+01DF6D\+01DF6F\+01DF73\+01DF75\+01DF77\+01DF79\+01DF7B\+01DF7D\+01DF7F';
    sigma_chars constant text := U&'\0558\058B\058C\05C8\05C9\0B53\0B54\1ADE\1ADF\1AEC\1AED\1AEE\1AEF\1AF0\208F\209D'
        '\209E\209F\A7DD\A7E2\AB6C\AB6D\+0107BB\+0107BC\+0107BD\+0107BE\+0107BF\+010EC9\+010ECA\+010ECB\+010ECC\+010ECD'
        '\+010ECE\+010ECF\+010EF0\+010EF1\+010EF2\+010EF3\+010EF4\+010EF5\+010EF6\+010EF7\+010EF8\+010EF9\+011DF0\+01D127\+01D128\+01D25B'
        '\+01D25C\+01D6A6\+01DF1F\+01DF20\+01DF21\+01DF22\+01DF23\+01DF24\+01DF2B\+01DF2C\+01DF2D\+01DF2E\+01DF2F\+01DF30\+01DF31\+01DF32'
        '\+01DF33\+01DF34\+01DF35\+01DF36\+01DF37\+01DF38\+01DF39\+01DF3A\+01DF3B\+01DF3C\+01DF3D\+01DF3E\+01DF3F\+01DF40\+01DF41\+01DF42'
        '\+01DF43\+01DF44\+01DF45\+01DF46\+01DF47\+01DF48\+01DF49\+01DF4A\+01DF4B\+01DF4C\+01DF4D\+01DF4E\+01DF4F\+01DF50\+01DF51\+01DF52'
        '\+01DF53\+01DF54\+01DF55\+01DF56\+01DF57\+01DF58\+01DF59\+01DF5A\+01DF5B\+01DF5C\+01DF5D\+01DF5E\+01DF5F\+01DF60\+01DF61\+01DF62'
        '\+01DF63\+01DF64\+01DF65\+01DF66\+01DF67\+01DF68\+01DF69\+01DF6A\+01DF6B\+01DF6C\+01DF6D\+01DF6E\+01DF6F\+01DF70\+01DF71\+01DF72'
        '\+01DF73\+01DF74\+01DF75\+01DF76\+01DF77\+01DF78\+01DF79\+01DF7A\+01DF7B\+01DF7C\+01DF7D\+01DF7E\+01DF7F\+01DF90\+01DF91\+01DF92'
        '\+01DF93\+01DF94\+01DF95\+01DF96\+01DFCD\+01DFCE\+01DFCF\+01DFD0\+01DFD1\+01DFD2\+01DFD3\+01DFD4\+01DFD5\+01DFD6\+01DFD7\+01DFD8'
        '\+01DFD9\+01DFDA\+01DFDB\+01DFDC\+01DFDD\+01DFDE\+01DFDF\+01DFE0\+01DFE1\+01DFE2\+01DFE3\+01DFE4\+01DFE5\+01DFE6\+01DFE7\+01DFE8'
        '\+01DFE9\+01DFEA\+01DFEB\+01DFEC\+01DFED\+01DFEE\+01DFEF\+01DFF0\+01DFF1\+01DFF2\+01DFF3\+01DFF4\+01DFF5\+01DFF6\+01DFF7\+01DFF8'
        '\+01DFF9\+01DFFA\+01DFFB\+01DFFC\+01DFFD\+01DFFE\+01DFFF';
    bad text;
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
        -- \03C3 and \03C2 are the two lower-case sigmas.
        EXECUTE format('SELECT %I FROM %s WHERE %I <> translate(%I, $1, '''') AND %I ~ $2 LIMIT 1',
                       col.attname, col.tbl, col.attname, col.attname, col.attname)
        INTO bad USING sigma_chars, U&'[\03C3\03C2]';
        IF bad IS NOT NULL THEN
            RAISE EXCEPTION 'fold version 2 cannot recompute %.% "%": rename or remove it on the old release',
                col.tbl, col.attname, bad;
        END IF;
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
