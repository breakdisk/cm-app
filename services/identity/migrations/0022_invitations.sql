-- One invitation: one lower-case address, one company, one use. Only the
-- SHA-256 of the link token is stored.
CREATE TABLE IF NOT EXISTS identity.invitations (
    id           UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id    UUID        NOT NULL REFERENCES identity.tenants(id) ON DELETE CASCADE,
    email        TEXT        NOT NULL CHECK (email = lower(email)),
    role         TEXT        NOT NULL,
    first_name   TEXT        NOT NULL DEFAULT '',
    last_name    TEXT        NOT NULL DEFAULT '',
    phone        TEXT,
    store_name   TEXT,
    token_hash   TEXT        NOT NULL UNIQUE,
    invited_by   UUID        NOT NULL,
    expires_at   TIMESTAMPTZ NOT NULL,
    accepted_at  TIMESTAMPTZ,
    accepted_by  UUID,
    cancelled_at TIMESTAMPTZ,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_invitations_pending_per_company
    ON identity.invitations (tenant_id, email)
    WHERE accepted_at IS NULL AND cancelled_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_invitations_pending_email
    ON identity.invitations (email)
    WHERE accepted_at IS NULL AND cancelled_at IS NULL;

ALTER TABLE identity.tenants
    ADD COLUMN IF NOT EXISTS vendor_signup_enabled BOOLEAN NOT NULL DEFAULT false;
