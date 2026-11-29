use crate::db::Database;
use color_eyre::eyre::Result;
use parking_lot::Mutex;
use poise::serenity_prelude::{
    ChannelId, Context, CreateAllowedMentions, CreateAttachment, CreateMessage, Mentionable,
    Message, MessageId, MessageReference, MessageReferenceKind, Reaction, ReactionType,
};
use rustc_hash::FxHashMap;
use serde::Deserialize;
use std::sync::Arc;

/// Serializes multi-message starboard posts per destination channel, independent of config reloads.
#[derive(Default)]
pub struct StarboardLocks {
    by_channel: Mutex<FxHashMap<ChannelId, Arc<tokio::sync::Mutex<()>>>>,
}

impl StarboardLocks {
    pub fn lock_for(&self, channel_id: ChannelId) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.by_channel
                .lock()
                .entry(channel_id)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }
}

#[derive(Deserialize)]
pub struct Starboard {
    pub reaction_count: u64,
    /// Currently only supports unicode emojis.
    pub banned_reactions: Option<Vec<String>>,
    pub channel_id: ChannelId,
    pub ignored_channel_ids: Option<Vec<ChannelId>>,
}

impl Starboard {
    #[tracing::instrument(level = "trace", skip(self, message), fields(message_link = %message.link()))]
    /// Checks the reaction threshold and configured channel/reaction exclusions.
    pub fn does_starboard_apply(&self, message: &Message, reaction: &Reaction) -> bool {
        self.enough_reactions(message, reaction)
            && self.is_allowed_reaction(reaction)
            && self.is_channel_allowed(message.channel_id)
    }

    fn enough_reactions(&self, message: &Message, reaction: &Reaction) -> bool {
        let reaction_type = &reaction.emoji;
        let reaction_count = message
            .reactions
            .iter()
            .find(|reaction| reaction.reaction_type == *reaction_type)
            .map_or(0, |reaction| reaction.count);

        reaction_count >= self.reaction_count
    }

    fn is_allowed_reaction(&self, reaction: &Reaction) -> bool {
        if !matches!(reaction.emoji, ReactionType::Unicode(_)) {
            return true;
        }

        !self
            .banned_reactions
            .as_ref()
            .is_some_and(|banned_reactions| {
                banned_reactions
                    .iter()
                    .any(|banned_reaction| reaction.emoji.unicode_eq(banned_reaction))
            })
    }

    /// Atomically claims a message for the starboard.
    ///
    /// Returns `Ok(true)` if this call claimed the message, or `Ok(false)` if it was already claimed.
    pub async fn claim_recent_message(db: &Database, message_id: MessageId) -> Result<bool> {
        let message_id = u64::from(message_id);
        db.with(move |conn| {
            let inserted = conn.execute(
                "INSERT OR IGNORE INTO starboard_recent_message (message_id) VALUES (?1)",
                [message_id],
            )?;
            Ok(inserted == 1)
        })
        .await
    }

    #[cfg(test)]
    pub async fn has_recent_message(db: &Database, message_id: MessageId) -> Result<bool> {
        let message_id = u64::from(message_id);
        db.with(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM starboard_recent_message WHERE message_id = ?1)",
                [message_id],
                |row| row.get(0),
            )?)
        })
        .await
    }

    fn is_channel_allowed(&self, channel_id: ChannelId) -> bool {
        self.ignored_channel_ids
            .as_ref()
            .is_none_or(|ignored| !ignored.contains(&channel_id))
    }

    pub(crate) async fn reply(
        &self,
        ctx: &Context,
        locks: &StarboardLocks,
        message: &Message,
        reaction: &ReactionType,
    ) -> Result<()> {
        // Ensure that these messages are posted back to back in the starboard channel.
        let channel_lock = locks.lock_for(self.channel_id);
        let _lock = channel_lock.lock().await;

        let _ = self
            .channel_id
            .send_message(
                ctx,
                CreateMessage::new()
                    .content(format!(
                        "{message_author} in <#{channel_id}> ({channel_name})",
                        message_author = message.author.mention(),
                        channel_id = message.channel_id,
                        channel_name = message
                            .channel_id
                            .name(ctx)
                            .await
                            .unwrap_or("unknown".into()),
                    ))
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await;

        self.channel_id
            .send_message(
                ctx,
                CreateMessage::new().reference_message(
                    MessageReference::new(MessageReferenceKind::Forward, message.channel_id)
                        .message_id(message.id),
                ),
            )
            .await?;

        let emoji_message = CreateMessage::new();
        let mut send_emoji_message = true;
        let emoji_message = match &reaction {
            ReactionType::Unicode(emoji) => emoji_message.content(emoji),
            ReactionType::Custom { animated, id, .. } => emoji_message.add_file(
                CreateAttachment::url(
                    ctx,
                    &format!(
                        "https://cdn.discordapp.com/emojis/{}.{}",
                        id,
                        if *animated { "gif" } else { "png" }
                    ),
                )
                .await?,
            ),
            _ => {
                send_emoji_message = false;
                emoji_message
            }
        };

        if send_emoji_message {
            self.channel_id.send_message(ctx, emoji_message).await?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Starboard;
    use crate::db::Database;
    use poise::serenity_prelude::MessageId;

    #[tokio::test]
    async fn claim_recent_message_is_atomic_and_idempotent() {
        let db = Database::open_in_memory().unwrap();

        assert!(
            Starboard::claim_recent_message(&db, MessageId::from(1))
                .await
                .unwrap()
        );
        assert!(
            !Starboard::claim_recent_message(&db, MessageId::from(1))
                .await
                .unwrap(),
            "a duplicate claim must return false without erroring"
        );
        assert!(
            Starboard::has_recent_message(&db, MessageId::from(1))
                .await
                .unwrap()
        );
        assert!(
            !Starboard::has_recent_message(&db, MessageId::from(2))
                .await
                .unwrap()
        );
    }
}
