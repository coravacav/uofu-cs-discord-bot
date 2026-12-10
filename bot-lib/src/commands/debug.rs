use crate::{
    commands::is_stefan,
    data::PoiseContext,
    health,
    utils::{SendReplyEphemeral, format_duration},
};
use color_eyre::eyre::Result;
use poise::serenity_prelude::{Message, ReactionType};

#[poise::command(prefix_command, check = is_stefan)]
pub async fn debug_force_starboard(ctx: PoiseContext<'_>, message: Message) -> Result<()> {
    let emoji = ReactionType::Unicode("🧪".into());
    let config = ctx.data().config();
    for starboard in &config.starboards {
        starboard
            .reply(
                ctx.serenity_context(),
                &ctx.data().starboard_locks,
                &message,
                ctx.guild_id(),
                &emoji,
            )
            .await?;
    }

    Ok(())
}

#[poise::command(prefix_command, check = is_stefan)]
pub async fn debug_sql(ctx: PoiseContext<'_>, query: Vec<String>) -> Result<()> {
    let sql = query.join(" ");
    let reply = ctx
        .data()
        .db
        .with(move |conn| {
            let mut statement = conn.prepare(&sql)?;
            let column_count = statement.column_count();
            if column_count == 0 {
                return Ok(format!("{} rows changed", statement.execute([])?));
            }

            let columns = statement.column_names().collect::<Vec<_>>().join(" | ");
            let rows = statement
                .query_map([], |row| {
                    (0..column_count)
                        .map(|i| row.get::<_, rusqlite::types::Value>(i))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })?
                .map(|row| Ok(format!("{:?}", row?)))
                .collect::<rusqlite::Result<Vec<_>>>()?;

            Ok(format!("{columns}\n{}", rows.join("\n")))
        })
        .await?;

    // Discord rejects messages over 2000 characters.
    let reply: String = reply.chars().take(1990).collect();
    ctx.reply_ephemeral(format!("```\n{reply}\n```")).await?;

    Ok(())
}

/// Show the bot's uptime, gateway connection and database status
#[poise::command(slash_command, ephemeral = true, check = is_stefan)]
pub async fn status(ctx: PoiseContext<'_>) -> Result<()> {
    let report = health::check(&ctx.framework().shard_manager(), &ctx.data().db).await;

    let mut content = format!(
        "**Kingfisher {}**: {}\nUptime: {}\n",
        env!("CARGO_PKG_VERSION"),
        if report.is_healthy() {
            "healthy"
        } else {
            "unhealthy"
        },
        format_duration(ctx.data().started_at.elapsed()),
    );

    for (id, stage, latency) in &report.shards {
        let latency = latency.map_or("unknown".to_owned(), |latency| {
            format!("{} ms", latency.as_millis())
        });
        content.push_str(&format!("Shard {id}: {stage}, latency {latency}\n"));
    }

    match &report.db {
        Ok((schema_version, bytes)) => content.push_str(&format!(
            "Database: ok, schema v{schema_version}, {} KiB\n",
            bytes / 1024
        )),
        Err(error) => content.push_str(&format!("Database: {error}\n")),
    }

    content.push_str(&match health::check_heartbeat() {
        Ok(age) => format!("Heartbeat: {} ago", format_duration(age)),
        Err(error) => format!("Heartbeat: {error}"),
    });

    ctx.reply_ephemeral(content).await?;

    Ok(())
}
