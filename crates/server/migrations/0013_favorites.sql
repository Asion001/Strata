-- What a user starred: a file or folder by its row, which stays with it when
-- it is renamed or moved, or one of their mounts.
CREATE TABLE favorites (
    user_id    BIGINT NOT NULL REFERENCES users ON DELETE CASCADE,
    node_id    BIGINT REFERENCES nodes ON DELETE CASCADE,
    mount_id   BIGINT REFERENCES mounts ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((node_id IS NULL) <> (mount_id IS NULL)),
    UNIQUE (user_id, node_id),
    UNIQUE (user_id, mount_id)
);
CREATE INDEX favorites_node ON favorites (node_id);
CREATE INDEX favorites_mount ON favorites (mount_id);
