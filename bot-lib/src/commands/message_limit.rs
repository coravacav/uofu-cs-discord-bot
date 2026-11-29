use crate::{
    data::PoiseContext,
    message_limit::{
        GuildLimitEntry, MessageLimit, delete_limit, get_current_mt_date, get_next_midnight_mt,
        query_self_imposed_guilds, query_user_count, query_user_limit,
        query_user_limits_all_guilds, remove_limit_and_count, replace_limit,
    },
};
use color_eyre::eyre::{OptionExt, Result};
use jiff::Timestamp;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, CreateActionRow, CreateButton, CreateInteractionResponse,
    CreateInteractionResponseMessage, GuildId, User, UserId,
};
use std::time::Duration;

fn generate_progress_bar(current: u64, max: u64) -> String {
    let percentage = if max > 0 {
        (current as f64 / max as f64 * 100.0).min(100.0)
    } else {
        0.0
    };

    let filled = (percentage / 10.0).round() as usize;
    let empty = 10 - filled;

    format!(
        "[{}{}] {:.0}%",
        "█".repeat(filled),
        "░".repeat(empty),
        percentage
    )
}

/// Parent command for message limit subcommands
#[poise::command(
    slash_command,
    subcommands("impose", "set", "view", "clear", "remove"),
    rename = "message_limit"
)]
pub async fn message_limit(_ctx: PoiseContext<'_>) -> Result<()> {
    Ok(())
}

/// Impose a message limit on a user (moderator only)
#[poise::command(
    slash_command,
    required_permissions = "MODERATE_MEMBERS",
    ephemeral = true,
    guild_only
)]
pub async fn impose(
    ctx: PoiseContext<'_>,
    #[description = "The user to impose a limit on"] user: User,
    #[description = "Daily message limit (must be positive)"] limit: u64,
) -> Result<()> {
    let user_id = user.id;
    let moderator_id = ctx.author().id;
    let guild_id = ctx.guild_id().ok_or_eyre("Must be used in a guild")?;

    replace_limit(
        &ctx.data().db,
        &ctx.data().message_limits,
        user_id,
        guild_id,
        limit,
        Some(moderator_id),
    )
    .await?;

    let components = vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("view_limit_{}", user_id))
            .label("View Progress")
            .style(ButtonStyle::Primary),
    ])];

    let reply = ctx
        .send(
            poise::CreateReply::default()
                .content(format!(
                    "✅ Set message limit of **{}** messages/day for {}.",
                    limit, user.name
                ))
                .components(components)
                .ephemeral(true),
        )
        .await?;

    let msg = reply.into_message().await?;
    handle_guild_buttons_with_timeout(ctx, &msg, user_id).await?;

    Ok(())
}

/// Set your own message limit
#[poise::command(slash_command, ephemeral = true, guild_only)]
pub async fn set(
    ctx: PoiseContext<'_>,
    #[description = "Daily message limit"] limit: u64,
) -> Result<()> {
    let user_id = ctx.author().id;
    let guild_id = ctx.guild_id().ok_or_eyre("Must be used in a guild")?;

    if let Some(existing) = query_user_limit(&ctx.data().db, user_id, guild_id).await?
        && existing.imposed_by.is_some()
    {
        ctx.say(
            "❌ You cannot modify a moderator-imposed limit. Contact a moderator to remove it.",
        )
        .await?;
        return Ok(());
    }

    replace_limit(
        &ctx.data().db,
        &ctx.data().message_limits,
        user_id,
        guild_id,
        limit,
        None,
    )
    .await?;

    let components = vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("view_limit_{}", user_id))
            .label("View Progress")
            .style(ButtonStyle::Primary),
        CreateButton::new(format!("clear_limit_{}", user_id))
            .label("Clear Limit")
            .style(ButtonStyle::Danger),
    ])];

    let reply = ctx
        .send(
            poise::CreateReply::default()
                .content(format!(
                    "✅ Set your daily message limit to **{}** messages.",
                    limit
                ))
                .components(components)
                .ephemeral(true),
        )
        .await?;

    let msg = reply.into_message().await?;
    handle_guild_buttons_with_timeout(ctx, &msg, user_id).await?;

    Ok(())
}

/// View message limit and progress (yours or another user's)
#[poise::command(slash_command, ephemeral = true)]
pub async fn view(
    ctx: PoiseContext<'_>,
    #[description = "The user to view (defaults to yourself)"] user: Option<User>,
) -> Result<()> {
    let db = &ctx.data().db;

    if let Some(guild_id) = ctx.guild_id() {
        let target = user.as_ref().unwrap_or_else(|| ctx.author());
        let target_id = target.id;

        let Some(limit_record) = query_user_limit(db, target_id, guild_id).await? else {
            let msg = if target_id == ctx.author().id {
                "ℹ️ No message limit set. Use `/message_limit set` to set one.".to_string()
            } else {
                format!("ℹ️ {} has no message limit set.", target.name)
            };
            ctx.say(msg).await?;
            return Ok(());
        };

        let mt_date = get_current_mt_date();
        let current_count = query_user_count(db, target_id, guild_id, &mt_date).await?;

        let is_self = target_id == ctx.author().id;
        let (content, components) =
            build_view_response(target_id, &limit_record, current_count, is_self);

        let reply = ctx
            .send(
                poise::CreateReply::default()
                    .content(content)
                    .components(components)
                    .ephemeral(true),
            )
            .await?;

        let msg = reply.into_message().await?;
        handle_guild_buttons_with_timeout(ctx, &msg, target_id).await?;
    } else {
        if user.as_ref().is_some_and(|u| u.id != ctx.author().id) {
            ctx.say("ℹ️ Viewing another user's limits is only available in a server.")
                .await?;
            return Ok(());
        }

        let user_id = ctx.author().id;
        let limits = query_user_limits_all_guilds(db, user_id).await?;

        if limits.is_empty() {
            ctx.say("ℹ️ No message limits set. Use `/message_limit set` in a server to set one.")
                .await?;
            return Ok(());
        }

        let mt_date = get_current_mt_date();
        let next_midnight = get_next_midnight_mt();
        let duration = next_midnight.duration_since(Timestamp::now());
        let hours = duration.as_hours();
        let minutes = duration.as_mins() % 60;

        let mut content = String::from("📊 **Message Limit Status**\n");

        for limit in &limits {
            let gid = GuildId::new(limit.guild_id);
            let guild_name = gid
                .to_partial_guild(ctx.serenity_context())
                .await
                .map(|g| g.name)
                .unwrap_or_else(|_| format!("Server {}", limit.guild_id));

            let count = query_user_count(db, user_id, gid, &mt_date).await?;
            let progress = generate_progress_bar(count, limit.daily_limit);
            let imposed = if let Some(mod_id) = limit.imposed_by {
                format!("<@{}>", mod_id)
            } else {
                "Self".to_string()
            };

            content.push_str(&format!(
                "\n**{}**\n{} / {} messages | {}\nImposed by: {}\n",
                guild_name, count, limit.daily_limit, progress, imposed
            ));
        }

        content.push_str(&format!(
            "\n**Time until reset:** {}h {}m (midnight MT)",
            hours, minutes
        ));

        ctx.send(
            poise::CreateReply::default()
                .content(content)
                .ephemeral(true),
        )
        .await?;
    }

    Ok(())
}

async fn build_dm_clear_buttons(
    ctx: &serenity::Context,
    guild_entries: &[GuildLimitEntry],
) -> Vec<CreateActionRow> {
    let mut rows = Vec::new();
    let mut current_row = Vec::new();

    for entry in guild_entries {
        let gid = GuildId::new(entry.guild_id);
        let guild_name = gid
            .to_partial_guild(ctx)
            .await
            .map(|g| g.name)
            .unwrap_or_else(|_| format!("Server {}", entry.guild_id));

        current_row.push(
            CreateButton::new(format!("dm_clear_limit_{}", entry.guild_id))
                .label(guild_name)
                .style(ButtonStyle::Danger),
        );

        if current_row.len() == 5 {
            rows.push(CreateActionRow::Buttons(std::mem::take(&mut current_row)));
        }
    }

    if !current_row.is_empty() {
        rows.push(CreateActionRow::Buttons(current_row));
    }

    rows
}

async fn handle_guild_buttons_with_timeout(
    ctx: PoiseContext<'_>,
    msg: &serenity::Message,
    target_user_id: UserId,
) -> Result<()> {
    let serenity_ctx = ctx.serenity_context();
    let guild_id = ctx.guild_id().ok_or_eyre("Must be used in a guild")?;
    let db = &ctx.data().db;
    let cache = &ctx.data().message_limits;

    loop {
        let interaction = msg
            .await_component_interaction(serenity_ctx)
            .timeout(Duration::from_secs(60))
            .await;

        let Some(interaction) = interaction else {
            break;
        };

        let custom_id = &interaction.data.custom_id;

        if custom_id.starts_with("view_limit_") || custom_id.starts_with("refresh_limit_") {
            let Some(limit_record) = query_user_limit(db, target_user_id, guild_id).await? else {
                interaction
                    .create_response(
                        serenity_ctx,
                        CreateInteractionResponse::UpdateMessage(
                            CreateInteractionResponseMessage::new()
                                .content("ℹ️ No message limit set.")
                                .components(vec![]),
                        ),
                    )
                    .await?;
                break;
            };

            let mt_date = get_current_mt_date();
            let current_count = query_user_count(db, target_user_id, guild_id, &mt_date).await?;

            let is_self = interaction.user.id == target_user_id;
            let (content, components) =
                build_view_response(target_user_id, &limit_record, current_count, is_self);

            interaction
                .create_response(
                    serenity_ctx,
                    CreateInteractionResponse::UpdateMessage(
                        CreateInteractionResponseMessage::new()
                            .content(content)
                            .components(components),
                    ),
                )
                .await?;
        } else if custom_id.starts_with("clear_limit_") {
            let clicker = interaction.user.id;
            if clicker != target_user_id {
                interaction
                    .create_response(
                        serenity_ctx,
                        CreateInteractionResponse::Message(
                            CreateInteractionResponseMessage::new()
                                .content("❌ You can only clear your own limit.")
                                .ephemeral(true),
                        ),
                    )
                    .await?;
                continue;
            }

            let Some(limit_record) = query_user_limit(db, target_user_id, guild_id).await? else {
                interaction
                    .create_response(
                        serenity_ctx,
                        CreateInteractionResponse::UpdateMessage(
                            CreateInteractionResponseMessage::new()
                                .content("ℹ️ No message limit is currently set.")
                                .components(vec![]),
                        ),
                    )
                    .await?;
                break;
            };

            if limit_record.imposed_by.is_some() {
                interaction
                    .create_response(
                        serenity_ctx,
                        CreateInteractionResponse::Message(
                            CreateInteractionResponseMessage::new()
                                .content(
                                    "❌ Only moderators can remove this limit. Contact a moderator.",
                                )
                                .ephemeral(true),
                        ),
                    )
                    .await?;
                continue;
            }

            delete_limit(db, cache, target_user_id, guild_id, false).await?;

            interaction
                .create_response(
                    serenity_ctx,
                    CreateInteractionResponse::UpdateMessage(
                        CreateInteractionResponseMessage::new()
                            .content("✅ Your message limit has been cleared.")
                            .components(vec![]),
                    ),
                )
                .await?;
            break;
        }
    }

    Ok(())
}

/// Clear your self-imposed message limit
#[poise::command(slash_command, ephemeral = true)]
pub async fn clear(ctx: PoiseContext<'_>) -> Result<()> {
    let user_id = ctx.author().id;
    let db = &ctx.data().db;
    let cache = &ctx.data().message_limits;

    if let Some(guild_id) = ctx.guild_id() {
        let Some(limit_record) = query_user_limit(db, user_id, guild_id).await? else {
            ctx.say("ℹ️ No message limit is currently set.").await?;
            return Ok(());
        };

        if limit_record.imposed_by.is_some() {
            ctx.say("❌ Only moderators can remove this limit. Contact a moderator.")
                .await?;
            return Ok(());
        }

        delete_limit(db, cache, user_id, guild_id, false).await?;

        ctx.say("✅ Your message limit has been cleared.").await?;
    } else {
        let guild_entries = query_self_imposed_guilds(db, user_id).await?;

        if guild_entries.is_empty() {
            ctx.say("ℹ️ You have no self-imposed message limits set in any server.")
                .await?;
            return Ok(());
        }

        let components = build_dm_clear_buttons(ctx.serenity_context(), &guild_entries).await;

        let reply = ctx
            .send(
                poise::CreateReply::default()
                    .content("Select a server to clear your message limit from:")
                    .components(components),
            )
            .await?;

        let msg = reply.into_message().await?;

        loop {
            let interaction = msg
                .await_component_interaction(ctx.serenity_context())
                .timeout(Duration::from_secs(60))
                .await;

            let Some(interaction) = interaction else {
                msg.delete(ctx.serenity_context()).await.ok();
                break;
            };

            let Some(guild_id_str) = interaction.data.custom_id.strip_prefix("dm_clear_limit_")
            else {
                continue;
            };

            let Ok(gid) = guild_id_str.parse::<u64>() else {
                continue;
            };
            let guild_id = GuildId::new(gid);

            delete_limit(db, cache, user_id, guild_id, true).await?;

            let guild_name = guild_id
                .to_partial_guild(ctx.serenity_context())
                .await
                .map(|g| g.name)
                .unwrap_or_else(|_| format!("Server {}", gid));

            let remaining = query_self_imposed_guilds(db, user_id).await?;

            if remaining.is_empty() {
                interaction
                    .create_response(
                        ctx.serenity_context(),
                        CreateInteractionResponse::UpdateMessage(
                            CreateInteractionResponseMessage::new()
                                .content(format!(
                                    "✅ Cleared your message limit for **{}**. You have no more self-imposed limits.",
                                    guild_name
                                ))
                                .components(vec![]),
                        ),
                    )
                    .await?;

                tokio::time::sleep(Duration::from_secs(5)).await;
                msg.delete(ctx.serenity_context()).await.ok();
                break;
            }

            let components = build_dm_clear_buttons(ctx.serenity_context(), &remaining).await;

            interaction
                .create_response(
                    ctx.serenity_context(),
                    CreateInteractionResponse::UpdateMessage(
                        CreateInteractionResponseMessage::new()
                            .content(format!(
                                "✅ Cleared your message limit for **{}**.\n\nSelect another server to clear:",
                                guild_name
                            ))
                            .components(components),
                    ),
                )
                .await?;
        }
    }

    Ok(())
}

/// Remove a message limit from a user (moderator only)
#[poise::command(
    slash_command,
    required_permissions = "MODERATE_MEMBERS",
    ephemeral = true,
    guild_only
)]
pub async fn remove(
    ctx: PoiseContext<'_>,
    #[description = "The user to remove the limit from"] user: User,
) -> Result<()> {
    let user_id = user.id;
    let guild_id = ctx.guild_id().ok_or_eyre("Must be used in a guild")?;
    let db = &ctx.data().db;

    let limit_exists = query_user_limit(db, user_id, guild_id).await?.is_some();

    if !limit_exists {
        ctx.say(format!("ℹ️ {} has no message limit set.", user.name))
            .await?;
        return Ok(());
    }

    remove_limit_and_count(db, &ctx.data().message_limits, user_id, guild_id).await?;

    ctx.say(format!("✅ Removed message limit for {}.", user.name))
        .await?;

    Ok(())
}

fn build_view_response(
    target_user_id: UserId,
    limit_record: &MessageLimit,
    current_count: u64,
    is_self: bool,
) -> (String, Vec<CreateActionRow>) {
    let next_midnight = get_next_midnight_mt();
    let duration_until_reset = next_midnight.duration_since(Timestamp::now());
    let hours_until_reset = duration_until_reset.as_hours();
    let minutes_until_reset = duration_until_reset.as_mins() % 60;

    let progress_bar = generate_progress_bar(current_count, limit_record.daily_limit);

    let imposed_text = if let Some(mod_id) = limit_record.imposed_by {
        format!("\n**Imposed by:** <@{}>", mod_id)
    } else {
        "\n**Imposed by:** Self".to_string()
    };

    let user_label = if is_self {
        String::new()
    } else {
        format!(" for <@{}>", target_user_id)
    };

    let content = format!(
        "📊 **Message Limit Status**{}\n\n\
         **Progress:** {} / {} messages\n\
         {}\n\
         **Time until reset:** {}h {}m (midnight MT){}\n",
        user_label,
        current_count,
        limit_record.daily_limit,
        progress_bar,
        hours_until_reset,
        minutes_until_reset,
        imposed_text
    );

    let mut buttons = vec![
        CreateButton::new(format!("refresh_limit_{}", target_user_id))
            .label("Refresh")
            .style(ButtonStyle::Secondary),
    ];

    if limit_record.imposed_by.is_none() && is_self {
        buttons.push(
            CreateButton::new(format!("clear_limit_{}", target_user_id))
                .label("Clear Limit")
                .style(ButtonStyle::Danger),
        );
    }

    let components = vec![CreateActionRow::Buttons(buttons)];

    (content, components)
}
