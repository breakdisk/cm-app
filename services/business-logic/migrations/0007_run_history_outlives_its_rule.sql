-- A rule that had run could not be deleted: the foreign key set rule_id to NULL
-- on delete, and rule_id is NOT NULL.
--
-- The history is an audit log, so it keeps the id of a rule that is gone. The
-- built-in rule is not stored in `rules`, so the key also refused to record it.

ALTER TABLE business_logic.rule_executions
    DROP CONSTRAINT IF EXISTS rule_executions_rule_id_fkey;
