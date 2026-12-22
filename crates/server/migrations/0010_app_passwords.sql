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

-- Sign-ins an app has started: it polls with one token while the user
-- opens a page with the other and allows it (`user_id` is set then). The
-- app password itself is only made when the app collects it.
CREATE TABLE login_flows (
    poll_hash  BYTEA PRIMARY KEY,
    flow_hash  BYTEA NOT NULL UNIQUE,
    client     TEXT NOT NULL,
    user_id    BIGINT REFERENCES users ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX login_flows_created ON login_flows (created_at);
