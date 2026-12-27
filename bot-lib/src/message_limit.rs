//! Daily message limits, which time out members who go over them.

use crate::{data::State, db::Database, utils::TimeoutExt};
use color_eyre::eyre::Result;
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use parking_lot::Mutex;
use poise::serenity_prelude::{self as serenity, CreateMessage, GuildId, UserId};
use rusqlite::{OptionalExtension, params};
use rustc_hash::FxHashSet;

#[derive(Debug)]
pub struct MessageLimit {
    pub daily_limit: u64,
    pub imposed_by: Option<u64>,
}

#[derive(Debug)]
pub struct GuildLimitEntry {
    pub guild_id: u64,
}

#[derive(Debug)]
pub struct GuildMessageLimit {
    pub guild_id: u64,
    pub daily_limit: u64,
    pub imposed_by: Option<u64>,
}

static DENVER: TimeZone = jiff::tz::get!("America/Denver");

/// In-memory index of `(user_id, guild_id)` pairs that currently have a message limit,
/// avoiding a SQLite query on every guild message for users without a limit.
#[derive(Default)]
pub struct MessageLimitCache {
    active: Mutex<FxHashSet<(UserId, GuildId)>>,
}

impl MessageLimitCache {
    pub fn load(db: &Database) -> Result<Self> {
        let pairs = db.with_sync(|conn| {
            let mut stmt = conn.prepare("SELECT user_id, guild_id FROM message_limit")?;
            let pairs = stmt
                .query_map([], |row| {
                    Ok((UserId::new(row.get(0)?), GuildId::new(row.get(1)?)))
                })?
                .collect::<rusqlite::Result<FxHashSet<_>>>()?;
            Ok(pairs)
        })?;

        Ok(Self {
            active: Mutex::new(pairs),
        })
    }

    pub fn has_limit(&self, user_id: UserId, guild_id: GuildId) -> bool {
        self.active.lock().contains(&(user_id, guild_id))
    }

    pub fn insert(&self, user_id: UserId, guild_id: GuildId) {
        self.active.lock().insert((user_id, guild_id));
    }

    pub fn remove(&self, user_id: UserId, guild_id: GuildId) {
        self.active.lock().remove(&(user_id, guild_id));
    }
}

fn now_mt() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(DENVER.clone())
}

/// Returns the current date in Mountain Time as `"YYYY-MM-DD"`.
pub fn get_current_mt_date() -> String {
    now_mt().date().to_string()
}

/// Returns the next midnight in Mountain Time.
pub fn get_next_midnight_mt() -> Timestamp {
    next_midnight_after(&now_mt())
}

fn next_midnight_after(now: &ZonedDateTime) -> Timestamp {
    now.tomorrow()
        .and_then(|tomorrow| tomorrow.start_of_day())
        .expect("tomorrow's midnight in Denver is representable")
        .timestamp()
}

pub async fn query_user_limit(
    db: &Database,
    user_id: UserId,
    guild_id: GuildId,
) -> Result<Option<MessageLimit>> {
    let (user_id, guild_id) = (u64::from(user_id), u64::from(guild_id));
    db.with(move |conn| {
        Ok(conn
            .query_row(
                "SELECT daily_limit, imposed_by FROM message_limit WHERE user_id = ?1 AND guild_id = ?2",
                [user_id, guild_id],
                |row| {
                    Ok(MessageLimit {
                        daily_limit: row.get(0)?,
                        imposed_by: row.get(1)?,
                    })
                },
            )
            .optional()?)
    })
    .await
}

pub async fn query_user_limits_all_guilds(
    db: &Database,
    user_id: UserId,
) -> Result<Vec<GuildMessageLimit>> {
    let uid = u64::from(user_id);
    db.with(move |conn| {
        let limits = conn
            .prepare(
                "SELECT guild_id, daily_limit, imposed_by FROM message_limit WHERE user_id = ?1",
            )?
            .query_map([uid], |row| {
                Ok(GuildMessageLimit {
                    guild_id: row.get(0)?,
                    daily_limit: row.get(1)?,
                    imposed_by: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(limits)
    })
    .await
}

pub async fn query_self_imposed_guilds(
    db: &Database,
    user_id: UserId,
) -> Result<Vec<GuildLimitEntry>> {
    let user_id = u64::from(user_id);
    db.with(move |conn| {
        let entries = conn
            .prepare(
                "SELECT guild_id FROM message_limit WHERE user_id = ?1 AND imposed_by IS NULL",
            )?
            .query_map([user_id], |row| {
                Ok(GuildLimitEntry {
                    guild_id: row.get(0)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(entries)
    })
    .await
}

pub async fn query_user_count(
    db: &Database,
    user_id: UserId,
    guild_id: GuildId,
    date: &str,
) -> Result<u64> {
    let (user_id, guild_id, date) = (u64::from(user_id), u64::from(guild_id), date.to_owned());
    db.with(move |conn| {
        Ok(conn
            .query_row(
                "SELECT count FROM message_count WHERE user_id = ?1 AND guild_id = ?2 AND reset_date = ?3",
                params![user_id, guild_id, date],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0))
    })
    .await
}

pub async fn increment_message_count(
    db: &Database,
    user_id: UserId,
    guild_id: GuildId,
    date: String,
) -> Result<u64> {
    let (user_id, guild_id) = (u64::from(user_id), u64::from(guild_id));
    db.with(move |conn| {
        // A row from an earlier day restarts at 1.
        Ok(conn.query_row(
            "INSERT INTO message_count (user_id, guild_id, count, reset_date) VALUES (?1, ?2, 1, ?3) \
             ON CONFLICT (user_id, guild_id) DO UPDATE SET \
                 count = CASE WHEN reset_date = excluded.reset_date THEN count + 1 ELSE 1 END, \
                 reset_date = excluded.reset_date \
             RETURNING count",
            params![user_id, guild_id, date],
            |row| row.get(0),
        )?)
    })
    .await
}

/// Create or replace a user's limit and restart today's count at zero.
pub async fn replace_limit(
    db: &Database,
    cache: &MessageLimitCache,
    user_id: UserId,
    guild_id: GuildId,
    daily_limit: u64,
    imposed_by: Option<UserId>,
) -> Result<()> {
    let (uid, gid) = (u64::from(user_id), u64::from(guild_id));
    let imposed_by = imposed_by.map(u64::from);
    let date = get_current_mt_date();
    db.with(move |conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO message_limit (user_id, guild_id, daily_limit, imposed_by) \
             VALUES (?1, ?2, ?3, ?4)",
            params![uid, gid, daily_limit, imposed_by],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO message_count (user_id, guild_id, count, reset_date) \
             VALUES (?1, ?2, 0, ?3)",
            params![uid, gid, date],
        )?;
        tx.commit()?;
        Ok(())
    })
    .await?;

    cache.insert(user_id, guild_id);
    Ok(())
}

/// Delete a user's limit in a guild, optionally only if it is self-imposed.
pub async fn delete_limit(
    db: &Database,
    cache: &MessageLimitCache,
    user_id: UserId,
    guild_id: GuildId,
    only_self_imposed: bool,
) -> Result<bool> {
    let (uid, gid) = (u64::from(user_id), u64::from(guild_id));
    let deleted = db
        .with(move |conn| {
            let rows = conn.execute(
                "DELETE FROM message_limit WHERE user_id = ?1 AND guild_id = ?2 \
                 AND (NOT ?3 OR imposed_by IS NULL)",
                params![uid, gid, only_self_imposed],
            )?;
            Ok(rows > 0)
        })
        .await?;

    if deleted {
        cache.remove(user_id, guild_id);
    }

    Ok(deleted)
}

/// Delete both the limit and count rows for a user in a guild (moderator removal).
pub async fn remove_limit_and_count(
    db: &Database,
    cache: &MessageLimitCache,
    user_id: UserId,
    guild_id: GuildId,
) -> Result<()> {
    let (uid, gid) = (u64::from(user_id), u64::from(guild_id));
    db.with(move |conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM message_limit WHERE user_id = ?1 AND guild_id = ?2",
            [uid, gid],
        )?;
        tx.execute(
            "DELETE FROM message_count WHERE user_id = ?1 AND guild_id = ?2",
            [uid, gid],
        )?;
        tx.commit()?;
        Ok(())
    })
    .await?;

    cache.remove(user_id, guild_id);
    Ok(())
}

async fn apply_timeout_and_notify(
    ctx: &serenity::Context,
    guild_id: GuildId,
    user_id: UserId,
    imposed_by: Option<UserId>,
    daily_limit: u64,
) -> Result<()> {
    let timeout_end = get_next_midnight_mt();

    if let Err(e) = guild_id.timeout_until(ctx, &user_id, timeout_end).await {
        tracing::warn!("Failed to timeout user {}: {}", user_id, e);
    }

    let user_result = user_id.to_user(ctx).await;
    if let Ok(user) = user_result {
        let dm_channel_result = user.create_dm_channel(ctx).await;
        if let Ok(dm_channel) = dm_channel_result {
            let message_content = if let Some(mod_id) = imposed_by {
                format!(
                    "⏰ **Message Limit Reached**\n\n\
                     You've hit your daily message limit of **{}** messages.\n\
                     This limit was imposed by a moderator (<@{}>).\n\n\
                     You've been timed out until **midnight Mountain Time** (<t:{}:R>).\n\n\
                     To have this limit removed, please contact a moderator.",
                    daily_limit,
                    mod_id,
                    timeout_end.as_second()
                )
            } else {
                format!(
                    "⏰ **Message Limit Reached**\n\n\
                     You've hit your self-imposed daily message limit of **{}** messages.\n\n\
                     You've been timed out until **midnight Mountain Time** (<t:{}:R>).\n\n\
                     **To opt out:** Use `/message_limit clear` to remove your limit.\n\
                     **To view progress:** Use `/message_limit view` anytime.",
                    daily_limit,
                    timeout_end.as_second()
                )
            };

            if let Err(e) = dm_channel
                .send_message(ctx, CreateMessage::new().content(message_content))
                .await
            {
                tracing::warn!("Failed to send DM to user {}: {}", user_id, e);
            }
        } else {
            tracing::warn!("Failed to create DM channel for user {}", user_id);
        }
    } else {
        tracing::warn!("Failed to fetch user {} for DM notification", user_id);
    }

    Ok(())
}

/// Track a guild message for limit enforcement.
pub async fn track_message_for_limit(
    ctx: &serenity::Context,
    data: &State,
    message: &serenity::Message,
) -> Result<()> {
    if message.author.bot {
        return Ok(());
    }

    let Some(guild_id) = message.guild_id else {
        return Ok(());
    };

    if message.content.trim_start().starts_with('/') {
        return Ok(());
    }

    let user_id = message.author.id;
    if !data.message_limits.has_limit(user_id, guild_id) {
        return Ok(());
    }

    let Some(limit_record) = query_user_limit(&data.db, user_id, guild_id).await? else {
        data.message_limits.remove(user_id, guild_id);
        return Ok(());
    };

    let mt_date = get_current_mt_date();
    let current_count = increment_message_count(&data.db, user_id, guild_id, mt_date).await?;

    if current_count > limit_record.daily_limit {
        apply_timeout_and_notify(
            ctx,
            guild_id,
            user_id,
            limit_record.imposed_by.map(UserId::new),
            limit_record.daily_limit,
        )
        .await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        DENVER, MessageLimitCache, delete_limit, get_current_mt_date, increment_message_count,
        next_midnight_after, query_self_imposed_guilds, query_user_count, query_user_limit,
        replace_limit,
    };
    use crate::db::Database;
    use jiff::civil::date;
    use poise::serenity_prelude::{GuildId, UserId};

    #[tokio::test]
    async fn limit_persistence_and_cache_stay_in_sync() {
        let db = Database::open_in_memory().unwrap();
        let cache = MessageLimitCache::load(&db).unwrap();

        let user = UserId::new(1);
        let moderator = UserId::new(2);
        let guild = GuildId::new(3);
        let other_guild = GuildId::new(4);

        assert!(!cache.has_limit(user, guild));
        assert!(query_user_limit(&db, user, guild).await.unwrap().is_none());
        assert!(
            replace_limit(&db, &cache, user, guild, 0, None)
                .await
                .is_err()
        );
        assert!(!cache.has_limit(user, guild));

        replace_limit(&db, &cache, user, guild, 5, None)
            .await
            .unwrap();
        replace_limit(&db, &cache, user, other_guild, 7, Some(moderator))
            .await
            .unwrap();
        assert!(cache.has_limit(user, guild));
        assert!(cache.has_limit(user, other_guild));

        let reloaded_cache = MessageLimitCache::load(&db).unwrap();
        assert!(reloaded_cache.has_limit(user, guild));
        assert!(reloaded_cache.has_limit(user, other_guild));

        let limit = query_user_limit(&db, user, guild).await.unwrap().unwrap();
        assert_eq!((limit.daily_limit, limit.imposed_by), (5, None));

        let self_imposed = query_self_imposed_guilds(&db, user).await.unwrap();
        assert_eq!(self_imposed.len(), 1);
        assert_eq!(self_imposed[0].guild_id, u64::from(guild));

        let today = get_current_mt_date();
        assert_eq!(query_user_count(&db, user, guild, &today).await.unwrap(), 0);
        for expected in 1..=3 {
            assert_eq!(
                increment_message_count(&db, user, guild, today.clone())
                    .await
                    .unwrap(),
                expected
            );
        }
        assert_eq!(
            query_user_count(&db, user, guild, "2000-01-01")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            increment_message_count(&db, user, guild, "2999-01-01".to_owned())
                .await
                .unwrap(),
            1,
            "a new day restarts the count"
        );

        assert!(
            !delete_limit(&db, &cache, user, other_guild, true)
                .await
                .unwrap()
        );
        assert!(cache.has_limit(user, other_guild));
        assert!(
            query_user_limit(&db, user, other_guild)
                .await
                .unwrap()
                .is_some(),
            "a self-imposed delete must keep a moderator's limit"
        );

        assert!(
            delete_limit(&db, &cache, user, other_guild, false)
                .await
                .unwrap()
        );
        assert!(!cache.has_limit(user, other_guild));
        assert!(
            query_user_limit(&db, user, other_guild)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn next_midnight_is_local_midnight_in_denver() {
        let evening = date(2026, 11, 27)
            .at(23, 30, 0, 0)
            .to_zoned_datetime(DENVER.clone())
            .unwrap();
        assert_eq!(
            next_midnight_after(&evening).to_string(),
            "2026-11-28T07:00:00Z"
        );
    }

    #[test]
    fn next_midnight_handles_dst_changes() {
        // Daylight saving ends on 2026-11-01, so midnight that day is still MDT (UTC-6).
        let before_fall_back = date(2026, 10, 31)
            .at(12, 0, 0, 0)
            .to_zoned_datetime(DENVER.clone())
            .unwrap();
        assert_eq!(
            next_midnight_after(&before_fall_back).to_string(),
            "2026-11-01T06:00:00Z"
        );
    }
}
