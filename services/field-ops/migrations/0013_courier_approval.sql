-- Ops approval for courier signups. A courier row starts inactive and is
-- activated by ops; `approved_at` tells "never approved" from "suspended".
--
-- The backfill runs only when the column is first added, so running this again
-- cannot approve couriers who are still waiting.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM information_schema.columns
         WHERE table_schema = 'field_ops'
           AND table_name   = 'couriers'
           AND column_name  = 'approved_at'
    ) THEN
        ALTER TABLE field_ops.couriers ADD COLUMN approved_at TIMESTAMPTZ NULL;

        -- Everyone already registered stays approved; is_active is left as is.
        UPDATE field_ops.couriers SET approved_at = created_at WHERE approved_at IS NULL;
    END IF;
END $$;

ALTER TABLE field_ops.couriers ADD COLUMN IF NOT EXISTS approved_by UUID NULL;

ALTER TABLE field_ops.couriers ALTER COLUMN is_active SET DEFAULT false;
