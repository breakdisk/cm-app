-- Which courier exception `exception_open_at` stands for, so that a late repeat
-- of an older resolution cannot clear a newer report. NULL for orders flagged
-- before this column existed.
ALTER TABLE omnideliv.orders
    ADD COLUMN IF NOT EXISTS exception_open_id UUID;
