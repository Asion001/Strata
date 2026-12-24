-- A password shown as a QR code. Until an app uses it, it ends at `expires_at`
-- or with the session that made it, whichever is first. Then both are null.
ALTER TABLE app_passwords
    ADD COLUMN expires_at TIMESTAMPTZ,
    ADD COLUMN session_hash BYTEA REFERENCES sessions ON DELETE CASCADE;
CREATE INDEX app_passwords_session ON app_passwords (session_hash);
