-- Passwords made for one app each (the official Nextcloud phone apps sign
-- in with one), revocable on their own. Random tokens, stored hashed.
CREATE TABLE app_passwords (
    id           BIGSERIAL PRIMARY KEY,
    user_id      BIGINT NOT NULL REFERENCES users ON DELETE CASCADE,
    name         TEXT NOT NULL,
    token_hash   BYTEA NOT NULL UNIQUE,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ
);
CREATE INDEX app_passwords_user ON app_passwords (user_id);

-- Sign-ins a user has allowed an app (it polls with the token hashed
-- here). The app password itself is only made when the app collects it;
-- the row then stays until it expires, so none is allowed twice.
CREATE TABLE login_flows (
    poll_hash  BYTEA PRIMARY KEY,
    user_id    BIGINT NOT NULL REFERENCES users ON DELETE CASCADE,
    client     TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    collected  BOOLEAN NOT NULL DEFAULT FALSE
);
CREATE INDEX login_flows_expires ON login_flows (expires_at);
