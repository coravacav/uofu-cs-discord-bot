-- How often each user has been timed out, per guild.
-- `active_until` is the last seen end of the current timeout in Unix
-- milliseconds, or NULL once it was removed. It may also be in the past, as
-- Discord sends no event when a timeout expires.
CREATE TABLE timeout_score (
    guild_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    count INTEGER NOT NULL DEFAULT 0 CHECK (count >= 0),
    active_until INTEGER,
    PRIMARY KEY (guild_id, user_id)
) STRICT;
