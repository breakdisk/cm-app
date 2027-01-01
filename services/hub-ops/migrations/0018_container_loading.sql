-- A box may travel in more than one container over its life (a road leg, then
-- sea). It may be in one unfinished container at a time; the loader checks that.
ALTER TABLE hub_ops.container_loose_pieces
    ADD COLUMN IF NOT EXISTS master_awb      TEXT,
    ADD COLUMN IF NOT EXISTS expected_pieces SMALLINT,
    ADD COLUMN IF NOT EXISTS loaded_by       UUID;
UPDATE hub_ops.container_loose_pieces SET master_awb = left(piece_awb, 16) WHERE master_awb IS NULL;
ALTER TABLE hub_ops.container_loose_pieces
    ADD CONSTRAINT container_loose_piece_once UNIQUE (container_id, piece_awb);
CREATE INDEX IF NOT EXISTS idx_container_loose_awb ON hub_ops.container_loose_pieces (tenant_id, piece_awb);
ALTER TABLE hub_ops.container_loose_pieces DROP CONSTRAINT IF EXISTS container_loose_piece_unique;
