-- Migration: 0020 — Identity: end a user's earlier sign-ins
--
-- A refresh token issued before this moment is refused. Set when the password
-- is reset. NULL (no backfill) ends nothing, and the version running during the
-- deploy never reads the column.

ALTER TABLE identity.users
    ADD COLUMN IF NOT EXISTS sessions_valid_from TIMESTAMPTZ;
