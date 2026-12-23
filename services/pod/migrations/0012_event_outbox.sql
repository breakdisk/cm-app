-- Events waiting for the broker. A row is written in the transaction that
-- submits its proof, so a proof never exists without its event, and the relay
-- sends rows in seq order until each is marked published.
CREATE TABLE IF NOT EXISTS pod.event_outbox (
    seq          BIGSERIAL   PRIMARY KEY,
    event_id     UUID        NOT NULL UNIQUE,
    tenant_id    UUID        NOT NULL,
    topic        TEXT        NOT NULL,
    -- The whole envelope as it goes on the wire.
    payload      TEXT        NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    published_at TIMESTAMPTZ,
    attempts     INTEGER     NOT NULL DEFAULT 0,
    last_error   TEXT
);

CREATE INDEX IF NOT EXISTS event_outbox_unpublished_idx
    ON pod.event_outbox (seq)
    WHERE published_at IS NULL;
