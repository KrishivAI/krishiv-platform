-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
--
-- signing_keys_put_set (ID1-g): `platformd serve` now replaces its signing key on a schedule, so its issuer has up to
-- one `next` key, one `current` key and the `previous` ones still accepted. This puts the whole set in one statement
-- and retires every other key of the issuer, whatever its state: a key in no set is one this install no longer signs
-- with or accepts (its time is over, or its signer file was removed because it was believed stolen). Like
-- signing_key_publish_current, which a `platformd` of the version before still calls, it lives here because the
-- cross-organization role cannot read `signing_keys`; the retired kids are returned for the log.
--
-- `signing_key_put` still refuses a key that would go back a state, so an old signer file brought back fails here
-- instead of making a retired key good again.

SET lock_timeout = '5s';

CREATE FUNCTION signing_keys_put_set(key_issuer text, current_kid text, current_public bytea,
                                     current_not_before timestamptz, next_kid text, next_public bytea,
                                     next_not_before timestamptz, previous_kids text[])
RETURNS SETOF text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $fn$
BEGIN
    PERFORM signing_key_put(key_issuer, current_kid, current_public, 'current', current_not_before, NULL);
    IF next_kid IS NOT NULL THEN
        PERFORM signing_key_put(key_issuer, next_kid, next_public, 'next', next_not_before, NULL);
    END IF;
    UPDATE signing_keys SET state = 'previous'
    WHERE issuer = key_issuer AND kid = ANY (previous_kids) AND state IN ('next', 'current');
    RETURN QUERY
        UPDATE signing_keys SET state = 'retired', retired_at = coalesce(retired_at, clock_timestamp())
        WHERE issuer = key_issuer AND state <> 'retired' AND kid <> current_kid
          AND kid IS DISTINCT FROM next_kid AND kid <> ALL (coalesce(previous_kids, '{}'))
        RETURNING kid;
END
$fn$;
REVOKE EXECUTE ON FUNCTION signing_keys_put_set(text, text, bytea, timestamptz, text, bytea, timestamptz, text[])
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION signing_keys_put_set(text, text, bytea, timestamptz, text, bytea, timestamptz, text[])
    TO krishiv_platform_xorg;
