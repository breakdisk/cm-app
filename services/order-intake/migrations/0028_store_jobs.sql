-- Migration: 0028 - what order-intake knows about a neighborhood store's job
--
-- Projection of partner.job.changed and hub.store_parcel.changed, one row per
-- job. The two arrive on separate topics, so the shipment's status is worked
-- out from the row rather than from whichever event came last.

CREATE TABLE IF NOT EXISTS order_intake.store_jobs (
    tenant_id        UUID        NOT NULL,
    shipment_id      UUID        NOT NULL,
    job_id           UUID        NOT NULL,
    job_status       TEXT,
    job_version      BIGINT      NOT NULL DEFAULT -1,
    job_at           TIMESTAMPTZ,
    attempt_no       INTEGER     NOT NULL DEFAULT 0,
    job_reason       TEXT,
    parcel_status    TEXT,
    parcel_version   BIGINT      NOT NULL DEFAULT -1,
    parcel_at        TIMESTAMPTZ,
    parcel_device_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, shipment_id, job_id)
);
