-- API keys start being accepted. Until now they could be made but no service
-- took them.

ALTER TABLE identity.api_keys
    -- Who made it. What the key does is done in this person's name and never
    -- beyond what they may do themselves.
    ADD COLUMN IF NOT EXISTS created_by UUID REFERENCES identity.users(id) ON DELETE SET NULL;

-- Keys made before this were derived from the clock, so they can be guessed
-- from the time they were made. None was ever accepted, so none is in use.
UPDATE identity.api_keys SET is_active = FALSE WHERE created_by IS NULL;
