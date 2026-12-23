-- This installation's own random name: part of the file ids the phone apps
-- keep, so files of two servers are never taken for each other.
CREATE TABLE instance (
    one  BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (one),
    name TEXT NOT NULL
);
INSERT INTO instance (name) VALUES ('st' || substr(md5(gen_random_uuid()::text), 1, 10));
