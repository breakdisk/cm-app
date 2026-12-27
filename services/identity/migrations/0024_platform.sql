-- Company states, platform staff, and the history and switches of the platform.

-- All nullable, so the previous version of the service can still read and write
-- these tables.
ALTER TABLE identity.tenants
    ADD COLUMN IF NOT EXISTS review           TEXT CHECK (review IN ('waiting', 'rejected')),
    ADD COLUMN IF NOT EXISTS review_note      TEXT,
    ADD COLUMN IF NOT EXISTS submitted_at     TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS restricted_at    TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS restriction_note TEXT,
    ADD COLUMN IF NOT EXISTS trial_ends_at    TIMESTAMPTZ;

CREATE TABLE IF NOT EXISTS identity.platform_staff (
    id            UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    email         TEXT        NOT NULL UNIQUE CHECK (email = lower(email)),
    level         TEXT        NOT NULL CHECK (level IN ('owner', 'reviewer')),
    active        BOOLEAN     NOT NULL DEFAULT TRUE,
    firebase_uid  TEXT        UNIQUE,
    added_by      UUID,
    last_login_at TIMESTAMPTZ,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- What platform staff changed. Apart from tenant_audit_log, which companies read.
CREATE TABLE IF NOT EXISTS identity.platform_log (
    id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id   UUID,
    staff_id    UUID,
    actor_email TEXT        NOT NULL,
    action      TEXT        NOT NULL,
    old_value   JSONB,
    new_value   JSONB,
    reason      TEXT,
    ip          TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_platform_log_tenant
    ON identity.platform_log (tenant_id, created_at DESC);

-- One row.
CREATE TABLE IF NOT EXISTS identity.platform_settings (
    id                   BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    review_new_companies BOOLEAN NOT NULL DEFAULT FALSE
);

INSERT INTO identity.platform_settings (id) VALUES (TRUE) ON CONFLICT (id) DO NOTHING;
