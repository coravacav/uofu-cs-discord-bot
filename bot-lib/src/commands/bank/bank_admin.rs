use super::build_history_message;
use crate::{commands::is_stefan, data::PoiseContext, economy::Bank, utils::SayThenDelete};
use color_eyre::eyre::Result;
use poise::serenity_prelude::{Mentionable, User};

/// Inspect and manage other people's bank accounts
#[poise::command(
    slash_command,
    subcommands(
        "give_charity",
        "inspect_history",
        "inspect_balance",
        "global_rankings",
    )
)]
pub async fn bank_admin(_ctx: PoiseContext<'_>) -> Result<()> {
    Ok(())
}

/// For Stefan only, give charity.
#[poise::command(
    slash_command,
    ephemeral = true,
    hide_in_help = true,
    check = is_stefan
)]
pub async fn give_charity(
    ctx: PoiseContext<'_>,
    charity_recipient: User,
    amount: i64,
) -> Result<()> {
    let account = Bank::change(
        &ctx.data().db,
        charity_recipient.id,
        amount,
        String::from("Stefan is very generous"),
    )
    .await?;

    ctx.say(format!(
        "{} has their balance updated to {}",
        charity_recipient.mention(),
        account.balance
    ))
    .await?;

    Ok(())
}

/// See the last 20 transactions for a user
#[poise::command(slash_command, ephemeral = true)]
pub async fn inspect_history(ctx: PoiseContext<'_>, user: User) -> Result<()> {
    let user_id = user.id;

    let Some(history) = Bank::get_history(&ctx.data().db, user_id).await? else {
        ctx.say("No history found for that user").await?;
        return Ok(());
    };

    ctx.say_then_delete(build_history_message(history.into_iter(), user_id))
        .await?;

    Ok(())
}

/// See a user's balance
#[poise::command(slash_command, ephemeral = true)]
pub async fn inspect_balance(ctx: PoiseContext<'_>, user: User) -> Result<()> {
    let user_id = user.id;
    let account = Bank::get(&ctx.data().db, user_id).await?;

    ctx.say_then_delete(format!(
        "{}'s balance is {}",
        user.mention(),
        account.balance
    ))
    .await?;

    Ok(())
}

/// For stefan only, see the global rankings
#[poise::command(slash_command, ephemeral = true, check = is_stefan)]
pub async fn global_rankings(ctx: PoiseContext<'_>) -> Result<()> {
    let rankings = Bank::global_rankings(&ctx.data().db).await?;
    let mut message_text = String::from("### Global Rankings:\n");

    for (user_id, account) in rankings {
        message_text.push_str(&format!("{}: {}, ", user_id.mention(), account.balance));
    }

    ctx.say_then_delete(message_text).await?;

    Ok(())
}
