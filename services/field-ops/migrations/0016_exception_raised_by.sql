-- Who raised an exception. NULL means the courier; otherwise the ops user who
-- reported them on their behalf.
ALTER TABLE field_ops.assignment_exceptions
    ADD COLUMN IF NOT EXISTS raised_by UUID;
