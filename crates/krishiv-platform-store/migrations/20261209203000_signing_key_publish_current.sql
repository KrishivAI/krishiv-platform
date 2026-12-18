-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- signing_key_publish_current (J6-A2): `platformd serve` publishes the key it signs with as its issuer's `current` key
-- and, in the same statement, retires every other `current` key of that issuer. With one signing key and no rotation
-- yet, a second `current` row can only be a key this install no longer signs with: a signer file that was removed
-- (believed leaked) or not restored. Retired, every token of it fails and `retired_at` is set. The cross-organization
-- role cannot read `signing_keys`, so the retirement lives here; the retired kids are returned for the log.

SET lock_timeout = '5s';

CREATE FUNCTION signing_key_publish_current(key_issuer text, key_kid text, key_public bytea,
                                            key_not_before timestamptz)
RETURNS SETOF text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    PERFORM signing_key_put(key_issuer, key_kid, key_public, 'current', key_not_before, NULL);
    RETURN QUERY
        UPDATE signing_keys SET state = 'retired', retired_at = coalesce(retired_at, clock_timestamp())
        WHERE issuer = key_issuer AND state = 'current' AND kid <> key_kid
        RETURNING kid;
END
$fn$;
REVOKE EXECUTE ON FUNCTION signing_key_publish_current(text, text, bytea, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION signing_key_publish_current(text, text, bytea, timestamptz) TO krishiv_platform_xorg;
