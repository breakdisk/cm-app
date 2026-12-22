-- When a resolution's ExceptionResolved event reached the broker. NULL on a
-- resolved row means it still has to be sent. 0014 is the cash hand-in change.
ALTER TABLE field_ops.assignment_exceptions
    ADD COLUMN IF NOT EXISTS published_at TIMESTAMPTZ;

-- Earlier resolutions are not re-sent; resolving one again publishes it.
UPDATE field_ops.assignment_exceptions
   SET published_at = resolved_at
 WHERE resolved_at IS NOT NULL AND published_at IS NULL;

CREATE INDEX IF NOT EXISTS assignment_exceptions_unpublished_idx
    ON field_ops.assignment_exceptions (resolved_at)
    WHERE resolved_at IS NOT NULL AND published_at IS NULL;
