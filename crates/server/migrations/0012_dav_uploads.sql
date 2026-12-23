-- Uploads in parts from the phone apps (nc/parts.rs). The parts are files in
-- `<data dir>/parts/<token>`.
CREATE TABLE dav_uploads (
    user_id    BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- As the app named it.
    name       TEXT NOT NULL,
    token      TEXT NOT NULL UNIQUE,
    -- Size of the whole, if the app said it.
    total      BIGINT,
    -- Where its file goes, once it is being saved.
    destination TEXT,
    -- Set once it is a file: what the app was told.
    answer     JSONB,
    touched_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, name)
);
