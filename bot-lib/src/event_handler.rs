use std::sync::Arc;

use crate::{
    commands::handle_yeeting,
    data::State,
    handle_starboards::handle_starboards,
    message_limit::track_message_for_limit,
    text_detection::{kingfisher_reply_reactions, text_detection_and_reaction},
    timeout_leaderboard::track_member_timeout,
    utils::ForwardRefToTracing,
};
use color_eyre::eyre::Result;
use futures::StreamExt;
use poise::serenity_prelude::{self as serenity, CreateMessage};

pub async fn event_handler(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    data: State,
) -> Result<()> {
    match event {
        serenity::FullEvent::Message { new_message } => {
            let config = data.config();

            // Wordle bot detection
            if new_message.author.id == config.ids.wordle_bot_id
                && new_message.channel_id != config.ids.wordle_channel_id
            {
                let channel_id = new_message.channel_id;
                let _ = new_message.delete(ctx).await;

                // Skip sending another reminder if Kingfisher already just sent one.
                let kingfisher_already_said = channel_id
                    .messages_iter(ctx)
                    .take(2)
                    .any(|message| async move {
                        message.is_ok_and(|message| {
                            message.author.id == ctx.cache.current_user().id
                                && message.content.starts_with("Please use the wordle bot in")
                        })
                    })
                    .await;

                if kingfisher_already_said {
                    return Ok(());
                }

                channel_id
                    .send_message(
                        ctx,
                        CreateMessage::new().content(format!(
                            "Please use the wordle bot in <#{}>",
                            config.ids.wordle_channel_id
                        )),
                    )
                    .await?;

                return Ok(());
            }

            // Track message for limit enforcement
            track_message_for_limit(ctx, &data, new_message)
                .await
                .trace_err_ok();

            text_detection_and_reaction(ctx, data, new_message)
                .await
                .trace_err_ok();
        }
        serenity::FullEvent::ReactionAdd {
            add_reaction: reaction,
        } => {
            let Ok(message) = reaction.message(ctx).await else {
                let message_link = format!(
                    "https://discord.com/channels/{}/{}/{}",
                    reaction.guild_id.map(|id| id.get()).unwrap_or(0),
                    reaction.channel_id,
                    reaction.message_id
                );

                tracing::warn!("Failed to get message! {:?}", message_link);
                return Ok(());
            };

            let message = Arc::new(message);

            {
                let ctx = ctx.clone();
                let data = Arc::clone(&data);
                let message = Arc::clone(&message);
                tokio::spawn(
                    async move { handle_yeeting(&ctx, &data, &message).await.trace_err_ok() },
                );
            }

            {
                let ctx = ctx.clone();
                let data = Arc::clone(&data);
                let reaction_user = reaction.user_id;
                let reaction = reaction.emoji.clone();

                tokio::spawn(async move {
                    kingfisher_reply_reactions(&ctx, &data, reaction_user.as_ref(), reaction).await
                });
            }

            handle_starboards(ctx, data, &message, reaction)
                .await
                .trace_err_ok();
        }
        serenity::FullEvent::GuildMemberUpdate {
            old_if_available,
            event,
            ..
        } => {
            track_member_timeout(&data.db, old_if_available.as_ref(), event)
                .await
                .trace_err_ok();
        }
        serenity::FullEvent::InteractionCreate { .. } => {}
        serenity::FullEvent::Ratelimit { data } => {
            tracing::warn!("Ratelimited: {:?}", data);
        }
        _ => {}
    };

    Ok(())
}
