-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- CM-T5: renewal of a member's trust material.
--
-- `trust_version` is the digest of the verification keys and the certificate the member's files hold (never of the
-- private key), written after the files by the start (the spec's own material) and by the reconcile loop's trust
-- renewal only. Null means "not known": the loop writes the current material and stamps it.
SET lock_timeout = '5s';

ALTER TABLE compute_members ADD COLUMN trust_version text;

GRANT UPDATE (trust_version) ON compute_members TO krishiv_platform_xorg;
