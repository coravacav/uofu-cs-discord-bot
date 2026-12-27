use crate::{commands::is_stefan, data::PoiseContext};
use color_eyre::eyre::Result;

/// Find out if you're Stefan. Everyone who isn't gets timed out for 5 minutes.
#[poise::command(slash_command, ephemeral = true, guild_only)]
pub async fn am_i_stefan(ctx: PoiseContext<'_>) -> Result<()> {
    // The timeout and its announcement can take longer than the 3 seconds Discord waits for a reply.
    ctx.defer_ephemeral().await?;

    // Called here rather than as `check`, so it runs once and its errors still get a reply.
    match is_stefan(ctx).await {
        Ok(true) => {
            ctx.say("Yes, you are Stefan.").await?;
        }
        // `is_stefan` already timed them out and replied.
        Ok(false) => {}
        Err(error) => {
            ctx.say("You're not Stefan, and something broke while telling everyone.")
                .await?;
            return Err(error);
        }
    }

    Ok(())
}
