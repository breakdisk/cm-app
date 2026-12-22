-- Migration: 0022 - a hub scan ends only a leg that existed when it happened
--
-- A later leg that starts at the hub looks like a first leg once its pickup is
-- done. Only the times tell them apart.

-- Existing rows get the time of this migration, so no scan made before it
-- (including a replayed event) can close a leg that is open at rollout.
ALTER TABLE driver_ops.tasks
    ADD COLUMN IF NOT EXISTS created_at TIMESTAMPTZ NOT NULL DEFAULT NOW();

-- The latest time the parcel was scanned in; it never moves back.
ALTER TABLE driver_ops.hub_inbound_scans
    ADD COLUMN IF NOT EXISTS scanned_at TIMESTAMPTZ NOT NULL DEFAULT 'epoch';
