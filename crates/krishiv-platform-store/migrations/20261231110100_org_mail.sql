-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- The organization's mail server, for invitation and reset emails. A new table only.
SET lock_timeout = '5s';

-- One row an organization at most. A deleted server keeps its row with `host` null, so the version never repeats and
-- the day's count of emails is not reset by deleting and setting the server again. `password` is sealed by the
-- secrets store and bound to the organization, host, port and user name.
CREATE TABLE org_mail (
    org_id uuid PRIMARY KEY REFERENCES organizations (id),
    host text CHECK (octet_length(host) BETWEEN 1 AND 320),
    port integer CHECK (port IN (25, 465, 587, 2525)),
    encryption text CHECK (encryption IN ('tls', 'starttls', 'none')),
    username text CHECK (octet_length(username) BETWEEN 1 AND 320),
    password bytea,
    from_address text CHECK (octet_length(from_address) BETWEEN 3 AND 320),
    from_name text,
    version bigint NOT NULL DEFAULT 0,
    set_by uuid,
    set_at timestamptz NOT NULL DEFAULT now(),
    -- The UTC day of the last email, and how many were handed to the sender that day.
    count_day date,
    day_count integer NOT NULL DEFAULT 0,
    CHECK (num_nulls(host, port, encryption, from_address, from_name) IN (0, 5)),
    CHECK ((username IS NULL) = (password IS NULL)),
    CHECK (host IS NOT NULL OR username IS NULL),
    -- A password never goes over a connection in clear text.
    CHECK (username IS NULL OR encryption <> 'none')
);
-- The role that reads every organization sees that there is a row, never the server, the user or the password.
SELECT tenancy_apply('org_mail', 'organization', xorg_select => ARRAY['org_id']);
