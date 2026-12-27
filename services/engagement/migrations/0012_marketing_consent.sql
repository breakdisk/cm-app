-- Each customer's yes or no to marketing messages. Rows are only ever added:
-- the newest one (highest seq) for a phone or an email is the answer.
CREATE TABLE IF NOT EXISTS engagement.marketing_consents (
    seq        BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id  UUID        NOT NULL,
    account_id UUID,
    -- Normalised: a phone as its digits, an email lowercased.
    phone      TEXT,
    email      TEXT,
    -- The phone on the profile when the answer was given. Only a STOP reply
    -- looks at it; it never stands for a yes.
    profile_phone TEXT,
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
CREATE INDEX IF NOT EXISTS marketing_consents_profile_phone
    ON engagement.marketing_consents (profile_phone);

-- A marketing template needs the customer's yes; an order message does not. One
-- that does not say is held to the stricter rule. The platform's own templates
-- so far are all about an order.
ALTER TABLE engagement.notification_templates
    ADD COLUMN IF NOT EXISTS purpose TEXT NOT NULL DEFAULT 'marketing'
        CHECK (purpose IN ('order', 'marketing'));
UPDATE engagement.notification_templates SET purpose = 'order' WHERE tenant_id IS NULL;

-- Recipients a campaign held back.
ALTER TABLE engagement.campaigns
    ADD COLUMN IF NOT EXISTS total_skipped BIGINT NOT NULL DEFAULT 0;
