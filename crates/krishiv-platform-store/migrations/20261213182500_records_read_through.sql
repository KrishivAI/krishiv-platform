-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv AI
--
-- records_read_through: how far a member's event file
-- was read, and what of it was lost. The split of a member's time calls a second
-- `idle` only when the member's events through that second are known; every other second without a query is
-- `not_attributed`.

SET lock_timeout = '5s';

-- Everything the member wrote before this time is ingested, by the collector's clock and never past this database's.
-- It only moves forward. Null until a batch completes a read of the file to its end.
ALTER TABLE ingest_positions ADD COLUMN read_through timestamptz;
GRANT UPDATE (read_through) ON ingest_positions TO krishiv_platform_xorg;

-- A stretch of a member's events that nobody read: segments of its file were gone before the collector reached them.
-- Written in the transaction of the batch that names the loss; a batch sent again changes nothing.
CREATE TABLE ingest_gaps (
    org_id uuid NOT NULL,
    compute_id text NOT NULL,
    member_id text NOT NULL,
    stream text NOT NULL,
    -- The first segment after the loss.
    generation bigint NOT NULL,
    -- `read_through` before the loss; null when there was none, and the stretch starts with the member.
    lost_from timestamptz,
    -- The time of the first record after the loss; null until one comes, and the stretch lasts to the member's end.
    lost_to timestamptz,
    PRIMARY KEY (org_id, compute_id, member_id, stream, generation),
    -- The rows go with the member's position, 7 days after its end.
    FOREIGN KEY (org_id, compute_id, member_id, stream)
        REFERENCES ingest_positions (org_id, compute_id, member_id, stream) ON DELETE CASCADE
);
SELECT tenancy_apply('ingest_gaps', 'organization');
GRANT INSERT ON ingest_gaps TO krishiv_platform_xorg;
GRANT UPDATE (lost_to) ON ingest_gaps TO krishiv_platform_xorg;
