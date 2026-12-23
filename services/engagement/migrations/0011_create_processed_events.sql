-- Events this service has already acted on, so that one delivered twice does
-- not message the customer twice. Ids are only unique per topic here.
CREATE TABLE IF NOT EXISTS engagement.processed_events (
    topic        TEXT        NOT NULL,
    event_id     UUID        NOT NULL,
    processed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (topic, event_id)
);

-- Rows are pruned by age.
CREATE INDEX IF NOT EXISTS processed_events_processed_at
    ON engagement.processed_events (processed_at);
