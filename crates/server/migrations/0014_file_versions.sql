-- Earlier contents of files on hashed volumes. A write that replaces a file's
-- content copies the old row here first (same transaction, under the volume
-- lock). `node_id` is the file's `nodes.id`, which renames, moves within the
-- volume and the trash (and its restore) keep, so a file's history follows
-- it. A move to another volume is a copy then a delete: the copy starts
-- without history. Versions of files that are gone for good (also the source
-- of such a move) are removed by the hourly background job.
CREATE TABLE file_versions (
    id           BIGSERIAL PRIMARY KEY,
    volume_id    BIGINT NOT NULL REFERENCES volumes ON DELETE CASCADE,
    node_id      BIGINT NOT NULL,
    size         BIGINT NOT NULL,
    mtime        TIMESTAMPTZ NOT NULL,
    etag         TEXT,
    content_hash BYTEA,
    chunks       BYTEA[] NOT NULL,
    chunk_sizes  BIGINT[] NOT NULL,
    -- When this content was replaced.
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX file_versions_node ON file_versions (volume_id, node_id, created_at DESC);
-- Blob GC checks these references per volume, like `nodes_chunks`.
CREATE INDEX file_versions_chunks ON file_versions USING gin (chunks);
-- For finding versions whose file is in the trash.
CREATE INDEX trash_nodes_node ON trash_nodes (node_id);
