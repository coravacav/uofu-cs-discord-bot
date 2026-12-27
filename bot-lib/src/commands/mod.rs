//! Every slash and prefix command, one module per feature.
//!
//! New commands also have to be added to the command list in `bot/src/main.rs`.

mod admin;
mod am_i_stefan;
mod anon_notify;
mod aur_search;
mod bank;
mod cice;
mod class_commands;
mod clip_that;
mod course_catalog;
mod debug;
mod extract;
mod feedback;
mod help;
mod highlights;
mod message_limit;
mod mod_abuse;
mod nuke_channel;
mod reroll_reply;
mod sathya;
mod set_bot_role;
mod set_dog_role;
mod timeout;
mod timeout_leaderboard;
mod track_flight;
mod xkcd;
mod yeet;

pub use admin::*;
pub use am_i_stefan::*;
pub use anon_notify::*;
pub use aur_search::*;
pub use bank::*;
pub use cice::*;
pub use class_commands::*;
pub use clip_that::*;
pub use course_catalog::*;
pub use debug::*;
pub use extract::*;
pub use feedback::*;
pub use help::*;
pub use highlights::*;
pub use message_limit::*;
pub use mod_abuse::*;
pub use nuke_channel::*;
pub use reroll_reply::*;
pub use sathya::*;
pub use set_bot_role::*;
pub use set_dog_role::*;
pub use timeout::*;
pub use timeout_leaderboard::*;
pub use track_flight::*;
pub use xkcd::*;
pub use yeet::*;

use crate::{data::PoiseContext, utils::TimeoutExt};
use color_eyre::eyre::{ContextCompat, OptionExt, Result};
use poise::serenity_prelude::{CreateMessage, Member, Mentionable};
use std::time::Duration;

pub async fn get_member(ctx: PoiseContext<'_>) -> Result<Member> {
    let author = ctx.author();
    let guild = ctx.guild().ok_or_eyre("Couldn't get guild")?.id;

    Ok(guild.member(ctx, author.id).await?)
}

/// Command check that only lets the configured owner through.
///
/// This has side effects: anyone else is timed out for 5 minutes, announced in the channel and
/// sent a reply, so callers must not reply again after `Ok(false)`.
pub async fn is_stefan(ctx: PoiseContext<'_>) -> Result<bool> {
    let author = ctx.author();
    let channel_id = ctx.channel_id();
    let guild_id = ctx.guild_id().wrap_err("No guild ID?")?;
    let owner_id = ctx.data().config().ids.owner_user_id;

    if author.id == owner_id {
        return Ok(true);
    }

    if guild_id
        .timeout(ctx, &author.id, Duration::from_secs(300))
        .await
        .is_err()
    {
        ctx.say("You're a mod why are you trying this? How dare you. You should know better.")
            .await?;
        return Ok(false);
    }

    channel_id
        .send_message(
            &ctx,
            CreateMessage::new().content(format!(
                "{} dared to impersonate Stefan, they were timed out for 5 minutes",
                author.mention()
            )),
        )
        .await?;

    ctx.say("PAH!").await?;

    Ok(false)
}
