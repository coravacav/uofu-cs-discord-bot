use crate::{data::State, starboard::Starboard};
use color_eyre::eyre::Result;
use poise::serenity_prelude::{Context, Message, Reaction, Timestamp};

pub async fn handle_starboards(
    ctx: &Context,
    data: State,
    message: &Message,
    reaction: &Reaction,
) -> Result<()> {
    if is_message_too_old(&message.timestamp) || data.yeet.is_starboard_excluded(message.id) {
        return Ok(());
    }

    let config = data.config();

    let matching_starboard = config
        .starboards
        .iter()
        .find(|starboard| starboard.does_starboard_apply(message, reaction));

    let Some(starboard) = matching_starboard else {
        return Ok(());
    };

    let message_link = message
        .id
        .link(message.channel_id, reaction.guild_id.or(message.guild_id));

    let claimed = match Starboard::claim_recent_message(&data.db, message.id).await {
        Ok(claimed) => claimed,
        Err(error) => {
            tracing::error!(
                ?error,
                %message_link,
                "Failed to claim a message for the starboard"
            );
            return Ok(());
        }
    };

    if !claimed {
        return Ok(());
    }

    if let Err(error) = starboard
        .reply(
            ctx,
            &data.starboard_locks,
            message,
            reaction.guild_id,
            &reaction.emoji,
        )
        .await
    {
        tracing::error!(
            ?error,
            %message_link,
            starboard_channel_id = %starboard.channel_id,
            "Failed to send a claimed message to the starboard"
        );
    }

    Ok(())
}

fn is_message_too_old(message_timestamp: &Timestamp) -> bool {
    message_timestamp.unix_timestamp()
        < (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * 7)).as_second()
}
