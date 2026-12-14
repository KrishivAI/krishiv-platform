-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- Auto mode, first step (T8 K2.4): Auto may move a compute's idle timeout and its `concurrency` within bounds, and never
-- a field that a person set. `krishiv_platform_computes::auto` reads the four columns and gives the values in effect.
--
-- A compute that exists stays `fixed`. Which of its values a person chose was not recorded, so both count as theirs:
-- when someone turns Auto on, it moves nothing until they give a field free. A 0.1 process does not know these
-- columns: a value it writes later is not pinned, and its computes are `fixed`.
SET lock_timeout = '5s';

ALTER TABLE computes
    ADD COLUMN mode text NOT NULL DEFAULT 'fixed' CHECK (mode IN ('auto', 'fixed')),
    -- `idle_timeout_min_s`, `idle_timeout_max_s`, `concurrency_min`, `concurrency_max`; one that is not set is absent.
    ADD COLUMN auto_bounds jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(auto_bounds) = 'object'),
    -- This default is for the rows that exist. An UPDATE would find none of them without a tenant set.
    ADD COLUMN pinned text[] NOT NULL DEFAULT '{idle_timeout,concurrency}' CHECK (pinned <@ ARRAY['idle_timeout', 'concurrency']),
    -- Auto's own values, by field. A `fixed` compute has none.
    ADD COLUMN auto_values jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(auto_values) = 'object'),
    ADD CONSTRAINT computes_fixed_has_no_auto_values CHECK (mode = 'auto' OR auto_values = '{}');
ALTER TABLE computes ALTER COLUMN pinned SET DEFAULT '{}';
