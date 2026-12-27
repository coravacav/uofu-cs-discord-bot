use crate::{data::PoiseContext, utils::SayThenDelete};
use color_eyre::eyre::Result;
use poise::serenity_prelude::Mentionable;
use rand::RngExt;

/// Flip a coin, optionally saying what it's for
#[poise::command(slash_command, rename = "coinflip")]
pub async fn coinflip(ctx: PoiseContext<'_>, optional_explanation: Option<String>) -> Result<()> {
    let heads = rand::rng().random_bool(0.5);
    let lands_on_its_side = rand::rng().random_bool(0.001);

    if lands_on_its_side {
        ctx.say(format!(
            "{} flipped a coin and it LANDED ON ITS SIDE??? (0.1% chance){}",
            ctx.author().mention(),
            optional_explanation
                .map(|reason| format!(" \"{reason}\""))
                .unwrap_or_default()
        ))
        .await?;

        return Ok(());
    }

    ctx.say_then_delete(format!(
        "{} flipped a coin and got {}{}",
        ctx.author().mention(),
        if heads { "heads" } else { "tails" },
        optional_explanation
            .map(|reason| format!(" \"{reason}\""))
            .unwrap_or_default()
    ))
    .await?;

    Ok(())
}
