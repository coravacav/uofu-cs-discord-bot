use crate::{
    data::PoiseContext,
    utils::{GetRelativeTimestamp, SendReplyEphemeral, TimeoutExt, parse_duration},
};
use color_eyre::eyre::{ContextCompat, Result};
use human_repr::HumanDuration;
use poise::serenity_prelude::{EditMessage, Mentionable, User};
use rand::prelude::*;
use std::{sync::Arc, time::Duration};

/// Time a user out for a while, with some flair (moderator only)
#[poise::command(slash_command, required_permissions = "MODERATE_MEMBERS", guild_only)]
pub async fn mod_abuse(
    ctx: PoiseContext<'_>,
    #[description = "Target of abuse"] target: User,
    #[description = "The amount of time to time target out, like '1h' or '3m'"] time_text: String,
    #[description = "Optional reason for the timeout"] reason: Option<String>,
) -> Result<()> {
    if time_text.len() > 20 {
        return ctx
            .reply_ephemeral("Send something reasonable, please.")
            .await;
    }

    let Some(time) = parse_duration(&time_text) else {
        return ctx
            .reply_ephemeral("Invalid time format! Say something like '1h' or '3m'")
            .await;
    };

    if time > Duration::from_secs(60 * 60 * 24 * 28) {
        return ctx
            .reply_ephemeral(
                "Discord isn't cool and doesn't let you time out for more than 28 days",
            )
            .await;
    }

    if time < Duration::from_secs(1) {
        return ctx.reply_ephemeral("_huh_").await;
    }

    let guild_id = ctx.guild_id().wrap_err("No guild ID?")?;

    let Ok((_, timeout_end)) = guild_id.timeout(ctx, &target.id, time).await else {
        ctx.say(format!(
            "Everyone laugh at {} with timeout privileges that dared to abuse them (to attempt to kill {}) and then STILL FAIL.",
            ctx.author().mention(),
            target.mention()
        ))
        .await?;

        return Ok(());
    };

    let reason = reason
        .map(|r| format!(" because \"{r}\""))
        .unwrap_or_default();

    let participate_verbiage: [&'static str; 2] = [
        (
            ["sentenced to not participate", "was previously timed out"],
            9,
        ),
        (
            [
                "banished to the shadow realm",
                "took a vacation in the shadow realm",
            ],
            1,
        ),
    ]
    .choose_weighted(&mut rand::rng(), |choice| choice.1)
    .unwrap()
    .0;

    let author_mention = ctx.author().mention();
    let target_mention = target.mention();

    let mut message = ctx
        .say(format!(
            "❗mod abuse alert❗\n\n{} has been {} by {}{}.\n\nThey will return {}.",
            target_mention,
            participate_verbiage[0],
            author_mention,
            reason,
            timeout_end.discord_relative_timestamp(),
        ))
        .await?
        .into_message()
        .await?;

    // Spawn the follow-up edit using the bot's HTTP client so the command returns
    // immediately and edits still succeed past Discord's 15-minute interaction token TTL.
    let http = Arc::clone(&ctx.serenity_context().http);
    tokio::spawn(async move {
        tokio::time::sleep(time.saturating_sub(Duration::from_secs(1))).await;
        let updated = format!(
            "❗mod abuse alert❗\n\n{} {} for {} by {}{}.\n\nThey have since returned.",
            target_mention,
            participate_verbiage[1],
            time.human_duration(),
            author_mention,
            reason
        );
        if let Err(error) = message
            .edit(&http, EditMessage::new().content(updated))
            .await
        {
            tracing::warn!(?error, "Failed to edit mod_abuse message after timeout");
        }
    });

    Ok(())
}
