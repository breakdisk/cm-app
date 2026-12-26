-- Why a vendor's application was turned down. The store itself becomes
-- `offboarded`.
ALTER TABLE omnideliv.vendors
    ADD COLUMN IF NOT EXISTS rejected_reason TEXT,
    ADD COLUMN IF NOT EXISTS rejected_at     TIMESTAMPTZ;
