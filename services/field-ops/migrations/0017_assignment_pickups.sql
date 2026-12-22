-- Pickup references the offering product declared for a job, and those the
-- courier has reported collected. Opaque to this service, like external_ref.
-- Empty for jobs offered before this migration.
ALTER TABLE field_ops.courier_assignments
    ADD COLUMN IF NOT EXISTS pickup_refs    UUID[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS collected_refs UUID[] NOT NULL DEFAULT '{}';
