-- Each customer's yes or no to marketing messages. Rows are only ever added:
-- the newest one (highest seq) for a phone or an email is the answer.
CREATE TABLE IF NOT EXISTS engagement.marketing_consents (
    seq        BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id  UUID        NOT NULL,
    account_id UUID,
    -- Normalised: a phone as its digits, an email lowercased.
    phone      TEXT,
    email      TEXT,
    granted    BOOLEAN     NOT NULL,
    source     TEXT        NOT NULL CHECK (source IN ('app', 'reply', 'staff')),
    wording    TEXT,
    actor_id   UUID,
    ip_address TEXT,
    at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (phone IS NOT NULL OR email IS NOT NULL)
);

CREATE INDEX IF NOT EXISTS marketing_consents_phone_latest
    ON engagement.marketing_consents (tenant_id, phone, seq DESC);
CREATE INDEX IF NOT EXISTS marketing_consents_email_latest
    ON engagement.marketing_consents (tenant_id, email, seq DESC);
-- A STOP reply names no company, so it is looked up by phone alone.
CREATE INDEX IF NOT EXISTS marketing_consents_phone
    ON engagement.marketing_consents (phone);

-- A marketing template needs the customer's yes; an order message does not.
ALTER TABLE engagement.notification_templates
    ADD COLUMN IF NOT EXISTS purpose TEXT NOT NULL DEFAULT 'order'
        CHECK (purpose IN ('order', 'marketing'));

-- Recipients a campaign held back.
ALTER TABLE engagement.campaigns
    ADD COLUMN IF NOT EXISTS total_skipped BIGINT NOT NULL DEFAULT 0;
