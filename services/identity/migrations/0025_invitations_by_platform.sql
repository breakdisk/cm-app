-- An invitation the platform sent, not the company. Defaulted, so the previous
-- version of the service keeps working on this table.
ALTER TABLE identity.invitations
    ADD COLUMN IF NOT EXISTS by_platform BOOLEAN NOT NULL DEFAULT FALSE;
