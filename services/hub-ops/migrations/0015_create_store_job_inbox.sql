-- A PARTNER_JOB_CHANGED that arrived before its parcel was written: the newest
-- version per job. Assignment reads it and deletes it; old rows are purged.
CREATE TABLE IF NOT EXISTS hub_ops.store_job_inbox (
    tenant_id     UUID        NOT NULL,
    job_id        UUID        NOT NULL,
    status        TEXT        NOT NULL,
    version       BIGINT      NOT NULL,
    rider_user_id UUID,
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, job_id)
);
CREATE INDEX IF NOT EXISTS store_job_inbox_age ON hub_ops.store_job_inbox (updated_at);
