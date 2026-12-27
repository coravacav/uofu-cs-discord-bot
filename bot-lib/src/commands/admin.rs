use crate::{commands::is_stefan, data::PoiseContext, utils::TimeoutExt};
use color_eyre::eyre::{OptionExt, Result};
use poise::serenity_prelude::UserId;

/// For Stefan only, moderation helpers
#[poise::command(
    slash_command,
    subcommands("remove_timeout"),
    guild_only,
    check = is_stefan
)]
pub async fn admin(_ctx: PoiseContext<'_>) -> Result<()> {
    Ok(())
}

/// For Stefan only, end a user's timeout early
#[poise::command(slash_command, ephemeral = true)]
pub async fn remove_timeout(ctx: PoiseContext<'_>, user: UserId) -> Result<()> {
    let guild_id = ctx.guild_id().ok_or_eyre("No guild ID?")?;

    if guild_id
        .timeout_until(ctx, &user, jiff::Timestamp::now())
        .await
        .is_err()
    {
        ctx.say("Failed to remove timeout").await?;
        return Ok(());
    }

    ctx.say("Removed timeout!").await?;

    Ok(())
}
