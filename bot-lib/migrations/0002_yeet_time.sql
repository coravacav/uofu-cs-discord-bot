-- How long each vote took to get someone yeeted, recorded once the timeout was applied.
CREATE TABLE yeet_time (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE INDEX yeet_time_user_id ON yeet_time (user_id, duration_ms);
