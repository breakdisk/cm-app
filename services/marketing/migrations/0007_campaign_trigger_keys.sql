-- One row per single-recipient campaign send that carried an idempotency key, so
-- the same journey step, rule event or spell of inactivity cannot send it twice.
--
-- Do not purge by age alone: the inactive-customer rule asks again every hour for
-- as long as a customer stays inactive.
CREATE TABLE IF NOT EXISTS marketing.campaign_trigger_keys (
    tenant_id       UUID        NOT NULL,
    campaign_id     UUID        NOT NULL,
    idempotency_key UUID        NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (campaign_id, idempotency_key)
);
