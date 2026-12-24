-- When a sweep last took the re-offer of a paid order nobody was offered, so
-- two sweeps cannot both offer it.
ALTER TABLE omnideliv.orders
    ADD COLUMN IF NOT EXISTS reoffer_claimed_at TIMESTAMPTZ;
