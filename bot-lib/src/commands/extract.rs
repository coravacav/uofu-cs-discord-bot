use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use color_eyre::eyre::{Result, bail};
use futures::StreamExt;
use poise::serenity_prelude::{ChannelId, Context, CreateMessage, MessageSnapshot};
use tokio::{
    fs,
    io::{AsyncWriteExt, BufWriter},
    sync::Semaphore,
    task::JoinSet,
};

use crate::{
    commands::{get_all_class_general_channels, is_stefan},
    data::PoiseContext,
    utils::ForwardRefToTracing,
};

const MAX_CONCURRENT_CHANNEL_BACKUPS: usize = 3;
const MAX_CONCURRENT_ATTACHMENT_DOWNLOADS: usize = 8;

/// For Stefan only, back up the messages of every class channel
#[poise::command(slash_command, ephemeral = true, guild_only, check = is_stefan)]
pub async fn extract_all_class_channels(ctx: PoiseContext<'_>) -> Result<()> {
    ctx.defer_ephemeral().await?;
    let config = ctx.data().config();
    let channels = get_all_class_general_channels(&ctx, &config).unwrap_or_default();
    let channels_len = channels.len();
    let completed_count = Arc::new(AtomicUsize::new(0));
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CHANNEL_BACKUPS));
    let http = ctx.data().http.clone();
    let notify_channel = config.ids.anon_notify_channel_id;

    for channel in channels {
        let ctx = ctx.serenity_context().clone();
        let completed_count = Arc::clone(&completed_count);
        let semaphore = Arc::clone(&semaphore);
        let http = http.clone();
        let channel_id = channel.id;

        tokio::spawn(async move {
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return;
            };
            read_chat(ctx, http, notify_channel, channel_id)
                .await
                .trace_err_ok();
            let count = completed_count.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::info!("Completed {count}/{channels_len} channels");
        });
    }

    ctx.reply("Process started!").await?;

    Ok(())
}

/// For Stefan only, back up the messages of this channel
#[poise::command(slash_command, ephemeral = true, guild_only, check = is_stefan)]
pub async fn extract_current_channel(ctx: PoiseContext<'_>) -> Result<()> {
    let channel_id = ctx.channel_id();
    let http = ctx.data().http.clone();
    let notify_channel = ctx.data().config().ids.anon_notify_channel_id;

    ctx.reply("Process started!").await?;

    let ctx = ctx.serenity_context().clone();
    tokio::spawn(async move {
        read_chat(ctx, http, notify_channel, channel_id)
            .await
            .trace_err_ok();
    });

    Ok(())
}

async fn read_chat(
    ctx: Context,
    http: reqwest::Client,
    notify_channel: ChannelId,
    channel_id: ChannelId,
) -> Result<()> {
    let directory_name = channel_id.name(&ctx).await?;
    backup_channel(&ctx, &http, notify_channel, channel_id, &directory_name).await?;
    Ok(())
}

pub(crate) struct ChannelBackup {
    pub directory: PathBuf,
    pub message_count: usize,
    pub attachment_count: usize,
    pub failed_attachment_count: usize,
}

/// Writes every message in the channel to `extracts/<directory_name>/messages.txt` and
/// downloads all attachments next to it. Only returns once every download has finished.
pub(crate) async fn backup_channel(
    ctx: &Context,
    http: &reqwest::Client,
    notify_channel: ChannelId,
    channel_id: ChannelId,
    directory_name: &str,
) -> Result<ChannelBackup> {
    let start = std::time::Instant::now();

    let directory = Arc::new(Path::new("extracts").join(directory_name));
    fs::create_dir_all(directory.as_ref()).await?;

    let message_output_file = fs::File::create(directory.join("messages.txt")).await?;
    let mut message_output_file = BufWriter::new(message_output_file);

    let mut messages = pin!(channel_id.messages_iter(ctx));

    let download_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_ATTACHMENT_DOWNLOADS));
    let mut line_buffer = String::new();
    let mut attachments = String::new();
    let mut downloads = JoinSet::new();
    let mut message_count = 0;

    while let Some(message) = messages.next().await {
        let Ok(message) = message else {
            tracing::warn!("Failed to get message {:?}", message);
            continue;
        };

        message_count += 1;
        let mut attachment_count = 0;
        attachments.clear();
        line_buffer.clear();

        for attachment in message.attachments.into_iter().chain(
            message
                .message_snapshots
                .iter()
                .flat_map(|m| m.attachments.clone()),
        ) {
            attachment_count += 1;
            let filename = format!(
                "{}.{}.{}",
                attachment_count, message.id, attachment.filename
            );
            write!(attachments, "\nAttachment {attachment_count}: {filename}")?;

            let directory = Arc::clone(&directory);
            let url = attachment.url.clone();
            let http = http.clone();
            let semaphore = Arc::clone(&download_semaphore);
            downloads.spawn(async move {
                let Ok(_permit) = semaphore.acquire_owned().await else {
                    bail!("download semaphore closed");
                };
                download_file(http, url, filename, &directory).await
            });
        }

        write!(
            line_buffer,
            "{:<25} ({})",
            message.author.name, message.timestamp
        )?;

        if !message.content.is_empty() {
            write!(line_buffer, "\n{}", message.content)?;
        }

        for MessageSnapshot { content, .. } in &message.message_snapshots {
            if !content.is_empty() {
                write!(line_buffer, "\nforwarded message -> {}", content)?;
            }
        }

        if !message.reactions.is_empty() {
            write!(line_buffer, "\nReactions:")?;
        }
        for reaction in &message.reactions {
            write!(
                line_buffer,
                " ({} - {})",
                reaction.reaction_type, reaction.count
            )?;
        }

        writeln!(line_buffer, "{attachments}\n")?;
        message_output_file
            .write_all(line_buffer.as_bytes())
            .await?;
    }

    let attachment_count = downloads.len();
    let mut failed_attachment_count = 0;
    while let Some(result) = downloads.join_next().await {
        if result
            .trace_err_ok()
            .and_then(|r| r.trace_err_ok())
            .is_none()
        {
            failed_attachment_count += 1;
        }
    }

    let footer = format!("Elapsed time: {:?} seconds\n", start.elapsed());
    message_output_file.write_all(footer.as_bytes()).await?;
    message_output_file.flush().await?;

    notify_channel
        .send_message(
            ctx,
            CreateMessage::new().content(format!("Done archiving {directory_name}")),
        )
        .await?;

    Ok(ChannelBackup {
        directory: directory.as_ref().clone(),
        message_count,
        attachment_count,
        failed_attachment_count,
    })
}

async fn download_file(
    http: reqwest::Client,
    url: String,
    filename: String,
    directory: &Path,
) -> Result<()> {
    let output_file = directory.join(filename);
    if fs::try_exists(&output_file).await.unwrap_or(false) {
        return Ok(());
    }

    tracing::info!("Downloading attachment {:?}", url);

    let response = http.get(&url).send().await?;
    if !response.status().is_success() {
        bail!("Failed to get attachment {url:?}: {}", response.status());
    }
    let bytes = response.bytes().await?;

    fs::write(output_file, &bytes).await?;

    Ok(())
}
