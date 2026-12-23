-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
-- `vended_keys.mode` takes `stage`: a key that only puts files into one load attempt's staging folder.
--
-- The list only grows, so every row passes. The lock is held for one scan of the keys cut since `vended_keys` was
-- made, one migration ago; the partitions get the check from their parent.
SET lock_timeout = '5s';

ALTER TABLE vended_keys
    DROP CONSTRAINT vended_keys_mode_check,
    ADD CONSTRAINT vended_keys_mode_check CHECK (
        mode IN ('read', 'write', 'write_files', 'delete_files', 'file_copy', 'version_copy', 'git_sides', 'commit',
                 'maintain', 'keeper', 'purge_org', 'net_restore', 'purged_check', 'stage')
    );
