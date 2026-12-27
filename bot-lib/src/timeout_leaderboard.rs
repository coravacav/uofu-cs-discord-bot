//! Counts how often members get timed out, from guild member update events.

use crate::db::Database;
use color_eyre::eyre::Result;
use jiff::Timestamp;
use poise::serenity_prelude::{self as serenity, GuildId, GuildMemberUpdateEvent, Member, UserId};
use rusqlite::{OptionalExtension, params};

/// What a member update means for the member's timeout state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimeoutChange {
    /// The member is not timed out.
    Inactive,
    /// The timeout that was already counted is still running, possibly with a new end.
    Continued { until: i64 },
    /// A timeout started that has not been counted yet.
    Started { until: i64 },
}

/// Decides whether a member update is a new timeout. All times are Unix milliseconds.
///
/// Member updates also fire for unrelated changes like roles and nicknames, so a
/// timeout only counts if the last seen one (`previous`) is over.
fn classify_timeout(previous: Option<i64>, reported: Option<i64>, now: i64) -> TimeoutChange {
    let is_active = |until: &i64| *until > now;

    match (previous.filter(is_active), reported.filter(is_active)) {
        (_, None) => TimeoutChange::Inactive,
        (Some(_), Some(until)) => TimeoutChange::Continued { until },
        (None, Some(until)) => TimeoutChange::Started { until },
    }
}

/// Whether a member update left the timeout as it was. `old` is the previous end
/// of the timeout, or `None` if the member's previous state is unknown.
fn is_timeout_unchanged(
    old: Option<Option<serenity::Timestamp>>,
    new: Option<serenity::Timestamp>,
) -> bool {
    old == Some(new)
}

/// Records the timeout state carried by a member update event.
///
/// Event handlers run concurrently, so an unrelated update that still carries a
/// timeout could be recorded after the removal of that timeout and count it again.
/// `old_member` comes from the cache in gateway order, before handlers are spawned,
/// so it reliably tells which updates to skip.
pub async fn track_member_timeout(
    db: &Database,
    old_member: Option<&Member>,
    event: &GuildMemberUpdateEvent,
) -> Result<()> {
    let old = old_member.map(|member| member.communication_disabled_until);
    if is_timeout_unchanged(old, event.communication_disabled_until) {
        return Ok(());
    }

    let until = event
        .communication_disabled_until
        .map(|until| until.unix_timestamp() * 1000 + i64::from(until.millisecond()));

    TimeoutLeaderboard::record(
        db,
        event.guild_id,
        event.user.id,
        until,
        Timestamp::now().as_millisecond(),
    )
    .await?;

    Ok(())
}

pub struct TimeoutLeaderboard;

impl TimeoutLeaderboard {
    /// Atomically updates the stored timeout state. Returns whether a new timeout was counted.
    async fn record(
        db: &Database,
        guild_id: GuildId,
        user_id: UserId,
        until: Option<i64>,
        now: i64,
    ) -> Result<bool> {
        let (guild_id, user_id) = (u64::from(guild_id), u64::from(user_id));
        db.with(move |conn| {
            let tx = conn.transaction()?;
            let previous: Option<i64> = tx
                .query_row(
                    "SELECT active_until FROM timeout_score WHERE guild_id = ?1 AND user_id = ?2",
                    [guild_id, user_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();

            let change = classify_timeout(previous, until, now);
            match change {
                TimeoutChange::Inactive => {
                    tx.execute(
                        "UPDATE timeout_score SET active_until = NULL \
                         WHERE guild_id = ?1 AND user_id = ?2 AND active_until IS NOT NULL",
                        [guild_id, user_id],
                    )?;
                }
                TimeoutChange::Continued { until } => {
                    tx.execute(
                        "UPDATE timeout_score SET active_until = ?3 \
                         WHERE guild_id = ?1 AND user_id = ?2 AND active_until <> ?3",
                        params![guild_id, user_id, until],
                    )?;
                }
                TimeoutChange::Started { until } => {
                    tx.execute(
                        "INSERT INTO timeout_score (guild_id, user_id, count, active_until) \
                         VALUES (?1, ?2, 1, ?3) \
                         ON CONFLICT (guild_id, user_id) DO UPDATE \
                         SET count = count + 1, active_until = excluded.active_until",
                        params![guild_id, user_id, until],
                    )?;
                }
            }
            tx.commit()?;

            Ok(matches!(change, TimeoutChange::Started { .. }))
        })
        .await
    }

    /// The `limit` most timed out users of a guild, highest count first.
    pub async fn rankings(
        db: &Database,
        guild_id: GuildId,
        limit: u32,
    ) -> Result<Vec<(UserId, u64)>> {
        let guild_id = u64::from(guild_id);
        db.with(move |conn| {
            let rankings = conn
                .prepare(
                    "SELECT user_id, count FROM timeout_score WHERE guild_id = ?1 \
                     ORDER BY count DESC, user_id LIMIT ?2",
                )?
                .query_map(params![guild_id, limit], |row| {
                    Ok((UserId::new(row.get(0)?), row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rankings)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::{TimeoutChange, TimeoutLeaderboard, classify_timeout, is_timeout_unchanged};
    use crate::db::Database;
    use poise::serenity_prelude::{GuildId, Timestamp, UserId};

    const GUILD: GuildId = GuildId::new(1);
    const USER: UserId = UserId::new(2);

    async fn record(db: &Database, until: Option<i64>, now: i64) -> bool {
        TimeoutLeaderboard::record(db, GUILD, USER, until, now)
            .await
            .unwrap()
    }

    async fn count(db: &Database, guild_id: GuildId) -> Option<u64> {
        TimeoutLeaderboard::rankings(db, guild_id, 10)
            .await
            .unwrap()
            .into_iter()
            .find_map(|(user_id, count)| (user_id == USER).then_some(count))
    }

    #[test]
    fn classifies_timeout_changes() {
        use TimeoutChange::{Continued, Inactive, Started};

        for (previous, reported, now, expected) in [
            // Never timed out, or an unrelated update.
            (None, None, 100, Inactive),
            // First timeout.
            (None, Some(200), 100, Started { until: 200 }),
            // The same timeout reported again.
            (Some(200), Some(200), 100, Continued { until: 200 }),
            // Extended and shortened while running.
            (Some(200), Some(300), 100, Continued { until: 300 }),
            (Some(200), Some(150), 100, Continued { until: 150 }),
            // Removed, by clearing the end or by setting it to now.
            (Some(200), None, 100, Inactive),
            (Some(200), Some(100), 100, Inactive),
            // Discord keeps reporting an end that has passed.
            (Some(200), Some(200), 200, Inactive),
            (None, Some(50), 100, Inactive),
            // A new timeout after the previous one expired.
            (Some(200), Some(300), 200, Started { until: 300 }),
        ] {
            assert_eq!(
                classify_timeout(previous, reported, now),
                expected,
                "previous {previous:?}, reported {reported:?}, now {now}"
            );
        }
    }

    #[test]
    fn only_updates_with_a_known_unchanged_timeout_are_skipped() {
        let end = |seconds| Some(Timestamp::from_unix_timestamp(seconds).unwrap());

        for (name, old, new, skipped) in [
            ("unchanged timeout", Some(end(200)), end(200), true),
            ("unchanged without timeout", Some(None), None, true),
            ("started", Some(None), end(200), false),
            ("extended", Some(end(200)), end(300), false),
            ("removed", Some(end(200)), None, false),
            ("no old member, timed out", None, end(200), false),
            ("no old member, not timed out", None, None, false),
        ] {
            assert_eq!(is_timeout_unchanged(old, new), skipped, "{name}");
        }
    }

    #[tokio::test]
    async fn one_continuous_timeout_counts_once() {
        let db = Database::open_in_memory().unwrap();

        assert!(record(&db, Some(200), 100).await);
        // Duplicate, extension, then an update past the original end.
        assert!(!record(&db, Some(200), 110).await);
        assert!(!record(&db, Some(400), 120).await);
        assert!(!record(&db, Some(400), 300).await);
        assert_eq!(count(&db, GUILD).await, Some(1));

        // Shortened to 350, so a timeout seen at 360 is a new one.
        assert!(!record(&db, Some(350), 310).await);
        assert!(record(&db, Some(500), 360).await);
        assert_eq!(count(&db, GUILD).await, Some(2));
    }

    #[tokio::test]
    async fn timeouts_after_removal_or_expiry_count_again() {
        let db = Database::open_in_memory().unwrap();

        assert!(record(&db, Some(1000), 100).await);
        assert!(!record(&db, None, 200).await);
        assert!(record(&db, Some(1000), 300).await);

        // `/admin remove_timeout` sets the end to the current time.
        assert!(!record(&db, Some(400), 400).await);
        assert!(record(&db, Some(1000), 500).await);

        // Expired without any event in between.
        assert!(record(&db, Some(2000), 1000).await);
        assert_eq!(count(&db, GUILD).await, Some(4));
    }

    #[tokio::test]
    async fn members_without_timeouts_are_not_stored() {
        let db = Database::open_in_memory().unwrap();

        assert!(!record(&db, None, 100).await);
        assert!(!record(&db, Some(50), 100).await);
        assert_eq!(count(&db, GUILD).await, None);
    }

    #[tokio::test]
    async fn restart_during_a_timeout_does_not_count_it_again() {
        let dir = std::env::temp_dir().join(format!(
            "kingfisher-timeout-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let path = dir.join("test.sqlite");

        let db = Database::open(&path).unwrap();
        assert!(record(&db, Some(200), 100).await);
        drop(db);

        let db = Database::open(&path).unwrap();
        assert!(!record(&db, Some(200), 150).await);
        assert_eq!(count(&db, GUILD).await, Some(1));
        assert!(record(&db, Some(400), 300).await);
        assert_eq!(count(&db, GUILD).await, Some(2));

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn guilds_are_tracked_separately() {
        let db = Database::open_in_memory().unwrap();
        let other_guild = GuildId::new(9);

        assert!(record(&db, Some(200), 100).await);
        assert_eq!(count(&db, other_guild).await, None);

        // The active timeout in the first guild doesn't hide this one.
        assert!(
            TimeoutLeaderboard::record(&db, other_guild, USER, Some(200), 100)
                .await
                .unwrap()
        );
        assert!(
            !TimeoutLeaderboard::record(&db, other_guild, USER, None, 110)
                .await
                .unwrap()
        );
        assert!(!record(&db, Some(200), 120).await);
        assert_eq!(count(&db, GUILD).await, Some(1));
        assert_eq!(count(&db, other_guild).await, Some(1));
    }

    #[tokio::test]
    async fn rankings_are_ordered_and_limited() {
        let db = Database::open_in_memory().unwrap();

        for (user_id, timeouts) in [(1, 1), (2, 3), (3, 2)] {
            for start in 0..timeouts {
                assert!(
                    TimeoutLeaderboard::record(
                        &db,
                        GUILD,
                        UserId::new(user_id),
                        Some(start + 1),
                        start,
                    )
                    .await
                    .unwrap()
                );
            }
        }

        assert_eq!(
            TimeoutLeaderboard::rankings(&db, GUILD, 2).await.unwrap(),
            [(UserId::new(2), 3), (UserId::new(3), 2)]
        );
    }
}
