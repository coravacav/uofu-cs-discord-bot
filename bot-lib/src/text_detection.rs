//! Automated replies to messages that match a configured response.

use crate::{config::ResponseKind, data::State, utils::ForwardRefToTracing};
use color_eyre::eyre::{Result, bail};
use parking_lot::Mutex;
use poise::serenity_prelude::{ChannelId, Context, Message, MessageId, ReactionType, UserId};
use rustc_hash::FxHashMap;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_STORED_REPLIES: usize = 2_048;
const REPLY_RETENTION: Duration = Duration::from_secs(60 * 60 * 24);

#[derive(Clone)]
pub struct KingfisherReplyMetadata {
    pub message_id: MessageId,
    pub channel_id: ChannelId,
    pub response: Arc<ResponseKind>,
    recorded_at: Instant,
}

#[derive(Default)]
pub struct LastReplyStore {
    by_user: Mutex<FxHashMap<UserId, KingfisherReplyMetadata>>,
}

impl LastReplyStore {
    pub fn record(
        &self,
        user_id: UserId,
        message_id: MessageId,
        channel_id: ChannelId,
        response: Arc<ResponseKind>,
    ) {
        let mut guard = self.by_user.lock();
        if guard.len() >= MAX_STORED_REPLIES {
            guard.retain(|_, meta| meta.recorded_at.elapsed() < REPLY_RETENTION);
        }
        guard.insert(
            user_id,
            KingfisherReplyMetadata {
                message_id,
                channel_id,
                response,
                recorded_at: Instant::now(),
            },
        );
    }

    pub fn get(&self, user_id: &UserId) -> Option<KingfisherReplyMetadata> {
        self.by_user.lock().get(user_id).cloned()
    }
}

pub async fn text_detection_and_reaction(
    ctx: &Context,
    data: State,
    message: &Message,
) -> Result<()> {
    if message.author == **ctx.cache.current_user() || message.author.bot {
        return Ok(());
    }

    let author = &message.author;
    let Some(guild_id) = message.guild_id else {
        return Ok(());
    };
    let channel_id = message.channel_id;
    let config = data.config();

    let author_has_role = author
        .has_role(ctx, guild_id, config.ids.bot_react_role_id)
        .await?;

    if !author_has_role {
        return Ok(());
    }

    let matched_response = config
        .ruleset_combinator
        .find_iter(&message.content)
        .filter_map(|name| match config.responses.get(&name) {
            Some(reply_config) => Some((name, reply_config)),
            None => {
                tracing::error!("Response {} not found, this shouldn't happen", name);
                None
            }
        })
        .filter_map(|(name, reply_config)| {
            data.reply_cooldowns
                .try_trigger(&name, reply_config, &message.content, &config)
        })
        .next();

    if let Some(response) = matched_response {
        let Some(response_text) = response.get_reply_text() else {
            bail!("No response found for message");
        };

        let owner_mention = config.ids.owner_user_id.get().to_string();
        if channel_id == config.ids.politics_channel_id && response_text.contains(&owner_mention) {
            tracing::info!("Message in politics silenced for pinging owner.");
            return Ok(());
        }

        let response_message = message.reply(&ctx, response_text.as_ref()).await?;

        data.last_reply_by_user.record(
            message.author.id,
            response_message.id,
            response_message.channel_id,
            response,
        );

        response_message
            .react(&ctx, ReactionType::Unicode("🗑️".to_string()))
            .await?;

        let ctx = ctx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            response_message
                .delete_reaction_emoji(&ctx, ReactionType::Unicode("🗑️".to_string()))
                .await
                .ok();
        });
    }

    Ok(())
}

pub async fn kingfisher_reply_reactions(
    ctx: &Context,
    data: &State,
    reaction_user: Option<&UserId>,
    reaction: ReactionType,
) {
    let Some(reaction_user) = reaction_user else {
        return;
    };

    match reaction {
        ReactionType::Unicode(u) if u == "🗑️" => {
            let Some(KingfisherReplyMetadata {
                message_id,
                channel_id,
                ..
            }) = data.last_reply_by_user.get(reaction_user)
            else {
                return;
            };

            channel_id
                .delete_message(&ctx, message_id)
                .await
                .trace_err_ok();
        }
        _ => {}
    }
}
