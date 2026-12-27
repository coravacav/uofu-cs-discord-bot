use crate::{data::PoiseContext, timeout_leaderboard::TimeoutLeaderboard};
use color_eyre::eyre::{OptionExt, Result};
use itertools::Itertools;
use poise::{
    CreateReply,
    serenity_prelude::{CreateAllowedMentions, Mentionable, UserId},
};

/// Keeps the message well below Discord's limit of 2000 characters.
const TIMEOUT_LEADERBOARD_SIZE: u32 = 20;

/// See who has been timed out the most, counted since this command was added
#[poise::command(slash_command, rename = "timeoutboard", ephemeral = true, guild_only)]
pub async fn timeout_leaderboard(ctx: PoiseContext<'_>) -> Result<()> {
    let guild_id = ctx.guild_id().ok_or_eyre("No guild ID?")?;
    let rankings =
        TimeoutLeaderboard::rankings(&ctx.data().db, guild_id, TIMEOUT_LEADERBOARD_SIZE).await?;

    ctx.send(
        CreateReply::default()
            .content(build_leaderboard_message(&rankings))
            .allowed_mentions(CreateAllowedMentions::new()),
    )
    .await?;

    Ok(())
}

fn build_leaderboard_message(rankings: &[(UserId, u64)]) -> String {
    if rankings.is_empty() {
        return String::from(
            "Nobody has been timed out yet. Only timeouts since this command was added count.",
        );
    }

    let lines = rankings
        .iter()
        .enumerate()
        .map(|(index, (user_id, count))| format!("{}. {}: {count}", index + 1, user_id.mention()))
        .join("\n");

    format!(
        "### Timeout leaderboard:\n{lines}\n\
         -# Self-timeouts, yeets and mod timeouts since this command was added."
    )
}

#[cfg(test)]
mod tests {
    use super::{TIMEOUT_LEADERBOARD_SIZE, build_leaderboard_message};
    use poise::serenity_prelude::UserId;

    #[test]
    fn lists_users_in_order() {
        let message = build_leaderboard_message(&[(UserId::new(5), 3), (UserId::new(4), 1)]);
        assert!(message.contains("\n1. <@5>: 3\n2. <@4>: 1\n"));
    }

    #[test]
    fn explains_an_empty_leaderboard() {
        assert!(build_leaderboard_message(&[]).starts_with("Nobody has been timed out yet."));
    }

    #[test]
    fn full_leaderboard_fits_in_a_message() {
        let rankings =
            vec![(UserId::new(u64::MAX - 1), u64::MAX); TIMEOUT_LEADERBOARD_SIZE as usize];
        assert!(build_leaderboard_message(&rankings).chars().count() < 2000);
    }
}
