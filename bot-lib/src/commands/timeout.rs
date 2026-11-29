use crate::{
    data::PoiseContext,
    utils::{GetRelativeTimestamp, TimeoutExt, parse_duration},
};
use color_eyre::eyre::{ContextCompat, Result};
use poise::serenity_prelude::Mentionable;
use std::{sync::Arc, time::Duration};

/// Discord interaction tokens expire after 15 minutes; skip deferred deletion beyond that.
const MAX_EPHEMERAL_DELETE_DELAY: Duration = Duration::from_secs(14 * 60);

#[poise::command(slash_command, ephemeral = true, guild_only)]
pub async fn timeout(
    ctx: PoiseContext<'_>,
    #[description = "The amount of time to time yourself out, like '1h' or '3m'"] time_text: String,
    #[description = "Hide the announcement of how long you'll be timed out"]
    hide_notification: Option<bool>,
) -> Result<()> {
    if time_text.len() > 20 {
        ctx.say("Send something reasonable, please.").await?;
        return Ok(());
    }

    let author = ctx.author();
    let Some(time) = parse_duration(&time_text) else {
        ctx.say("Invalid time format! Say something like '1h' or '3m'")
            .await?;

        return Ok(());
    };

    if time > Duration::from_secs(60 * 60 * 24 * 28) {
        ctx.say("Discord isn't cool and doesn't let you time out for more than 28 days")
            .await?;
        return Ok(());
    }

    if time < Duration::from_secs(1) {
        ctx.say("_huh_").await?;
        return Ok(());
    }

    let guild_id = ctx.guild_id().wrap_err("No guild ID?")?;

    let Ok((_, timeout_end)) = guild_id.timeout(ctx, &author.id, time).await else {
        ctx.say("Failed to time out! Ur too powerful :(").await?;
        return Ok(());
    };

    tracing::info!(
        "{} timed out until {} ({})",
        author.tag(),
        timeout_end,
        time_text
    );

    if let Some(true) = hide_notification {
        return Ok(());
    }

    // Skip the notification if the timeout is less than 3 seconds to avoid flickering
    if time < Duration::from_secs(3) {
        return Ok(());
    }

    ctx.say(format!(
        "{} has timed themselves out. They will return {}",
        author.mention(),
        timeout_end.discord_relative_timestamp(),
    ))
    .await?;

    if time <= MAX_EPHEMERAL_DELETE_DELAY
        && let poise::Context::Application(app_ctx) = ctx
    {
        let interaction = app_ctx.interaction.clone();
        let http = Arc::clone(&ctx.serenity_context().http);
        tokio::spawn(async move {
            tokio::time::sleep(time.saturating_sub(Duration::from_secs(1))).await;
            let _ = interaction.delete_response(&http).await;
        });
    }

    Ok(())
}
