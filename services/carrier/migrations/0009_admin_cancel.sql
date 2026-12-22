-- Operator cancel of an accepted marketplace booking.
--
-- Cancelling flags the refund as due; no money moves here. dispatch_attempted_at
-- is stamped before every assign call so a cancel cannot slip under one that is
-- still running.
ALTER TABLE carrier.marketplace_bookings
    ADD COLUMN IF NOT EXISTS admin_cancelled_at    TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS admin_cancelled_by    UUID,
    ADD COLUMN IF NOT EXISTS admin_cancel_reason   TEXT,
    ADD COLUMN IF NOT EXISTS refund_due            BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS dispatch_attempted_at TIMESTAMPTZ;
