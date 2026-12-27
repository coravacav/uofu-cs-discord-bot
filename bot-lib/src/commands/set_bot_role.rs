use crate::data::PoiseContext;
use color_eyre::eyre::{OptionExt, Result, WrapErr};

/// Let KingFisher automatically reply to your messages
#[poise::command(slash_command, rename = "reactme", ephemeral = true, guild_only)]
pub async fn add_bot_role(ctx: PoiseContext<'_>) -> Result<()> {
    let author = ctx.author();
    let guild = ctx.guild().ok_or_eyre("Couldn't get guild")?.id;
    let role_id = ctx.data().config().ids.bot_react_role_id;

    guild
        .member(ctx, author.id)
        .await
        .wrap_err("Couldn't get member")?
        .add_role(ctx, role_id)
        .await
        .wrap_err("Couldn't add role")?;

    ctx.say("Added role!").await?;

    Ok(())
}

/// Stop KingFisher from automatically replying to your messages
#[poise::command(slash_command, rename = "ignoreme", ephemeral = true, guild_only)]
pub async fn remove_bot_role(ctx: PoiseContext<'_>) -> Result<()> {
    let author = ctx.author();
    let guild = ctx.guild().ok_or_eyre("Couldn't get guild")?.id;
    let role_id = ctx.data().config().ids.bot_react_role_id;

    guild
        .member(ctx, author.id)
        .await
        .wrap_err("Couldn't get member")?
        .remove_role(ctx, role_id)
        .await
        .wrap_err("Couldn't remove role")?;

    ctx.say("Removed role!").await?;

    Ok(())
}
