-- Migration: 0032 — the partner whose saved rate a box was booked at
ALTER TABLE order_intake.shipments
    ADD COLUMN IF NOT EXISTS partner_carrier_id   UUID,
    ADD COLUMN IF NOT EXISTS partner_rate_version INT,
    ADD COLUMN IF NOT EXISTS partner_origin       TEXT;
