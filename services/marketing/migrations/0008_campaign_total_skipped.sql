-- Recipients the engagement service held back for want of a yes to marketing,
-- reported when it finishes a campaign.
ALTER TABLE marketing.campaigns
    ADD COLUMN IF NOT EXISTS total_skipped BIGINT NOT NULL DEFAULT 0;
