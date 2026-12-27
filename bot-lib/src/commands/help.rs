use crate::data::PoiseContext;
use color_eyre::eyre::Result;
use poise::{CreateReply, serenity_prelude::CreateEmbed};

/// Displays bot info and available commands
#[poise::command(slash_command, ephemeral = true)]
pub async fn help(ctx: PoiseContext<'_>) -> Result<()> {
    let help_text = ctx.data().config().help_text.clone();

    match help_text {
        Some(help_text) => {
            // An embed fits 4096 characters, a plain message only 2000.
            ctx.send(CreateReply::default().embed(CreateEmbed::new().description(&*help_text)))
                .await?;
        }
        None => {
            ctx.say("Help text could not be found. Please contact the bot owner to set it up.")
                .await?;
        }
    }

    Ok(())
}
