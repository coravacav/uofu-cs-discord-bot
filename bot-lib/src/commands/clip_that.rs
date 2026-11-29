use crate::{
    data::PoiseContext,
    utils::{ForwardRefToTracing, SayThenDelete},
};
use color_eyre::eyre::Result;
use futures::StreamExt;
use itertools::Itertools;
use parking_lot::Mutex;
use poise::serenity_prelude::{
    CreateAllowedMentions, CreateMessage, MessageBuilder, MessageId, Timestamp, UserId,
};
use regex::{Captures, Regex};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    collections::VecDeque,
    future,
    sync::LazyLock,
    time::{Duration, Instant},
};

const CLIP_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_TRACKED_CLIP_MESSAGES: usize = 1_024;
const MAX_TRACKED_COOLDOWNS: usize = 2_048;

static URL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"((?:http[s]?://.)?(?:www\.)?[-a-zA-Z0-9@%._\+~#=]{2,256}\.[a-z]{2,6}\b(?:[-a-zA-Z0-9@:%_\+.~#?&//=]*))",
    )
    .unwrap()
});

#[derive(Default)]
pub struct ClipThatState {
    cooldowns: Mutex<FxHashMap<UserId, Instant>>,
    sent_messages: Mutex<BoundedMessageIds>,
}

#[derive(Default)]
struct BoundedMessageIds {
    set: FxHashSet<MessageId>,
    order: VecDeque<MessageId>,
}

impl ClipThatState {
    fn check_and_record_cooldown(&self, user_id: UserId) -> bool {
        let mut cooldowns = self.cooldowns.lock();
        if cooldowns.len() >= MAX_TRACKED_COOLDOWNS {
            cooldowns.retain(|_, instant| instant.elapsed() < CLIP_COOLDOWN);
        }

        let old_time = cooldowns.insert(user_id, Instant::now());
        old_time.is_none_or(|last_time| last_time.elapsed() >= CLIP_COOLDOWN)
    }

    fn is_sent_clip(&self, message_id: MessageId) -> bool {
        self.sent_messages.lock().set.contains(&message_id)
    }

    fn record_sent_clip(&self, message_id: MessageId) {
        let mut guard = self.sent_messages.lock();
        if guard.set.insert(message_id) {
            guard.order.push_back(message_id);
            while guard.order.len() > MAX_TRACKED_CLIP_MESSAGES {
                if let Some(oldest) = guard.order.pop_front() {
                    guard.set.remove(&oldest);
                }
            }
        }
    }
}

/// Take the last X messages and make a nice new message that contains them all.
#[poise::command(slash_command, ephemeral = true)]
pub async fn clip_that(
    ctx: PoiseContext<'_>,
    #[description = "How many messages to clip (up to 10)"] amount: usize,
) -> Result<()> {
    if amount > 10 {
        ctx.say("You can only clip up to 10 messages at a time.")
            .await?;
        return Ok(());
    }

    ctx.defer_ephemeral().await?;

    let user_id = ctx.author().id;
    let clip_state = &ctx.data().clip_that;

    if !clip_state.check_and_record_cooldown(user_id) {
        ctx.say_then_delete("300 more seconds of no clipping :)")
            .await?;
        return Ok(());
    }

    let channel_id = ctx.channel_id();

    let mut new_message = MessageBuilder::new();
    new_message.mention(&user_id);
    new_message.push(" clipped chat!\n\n");

    let number_added = channel_id
        .messages_iter(ctx)
        .take(amount)
        .filter(|msg| {
            future::ready(
                !msg.as_ref()
                    .is_ok_and(|msg| clip_state.is_sent_clip(msg.id)),
            )
        })
        .collect::<Vec<_>>()
        .await
        .iter()
        .flatten()
        .rev()
        .chunk_by(|msg| msg.author.id)
        .into_iter()
        .flat_map(|(author, messages)| {
            let mut time_string = String::new();
            let mut clips = String::new();
            for msg in messages {
                time_string.push_str(&format!("{}, ", get_nice_date(msg.timestamp)));

                if msg.content.is_empty() && !msg.attachments.is_empty() {
                    clips.push_str("(image)\n");
                } else {
                    clips.push_str(&format!(
                        "> {}\n",
                        URL_REGEX.replace(&msg.content, |caps: &Captures| {
                            format!("<{}>", &caps[1])
                        })
                    ));
                }
            }

            if clips.is_empty() || time_string.is_empty() {
                return Err(());
            }

            time_string.pop();
            time_string.pop();

            new_message.mention(&author);
            new_message.push_safe(format!(" ({time_string})\n"));
            new_message.push_safe(clips);

            Ok(())
        })
        .count();

    if number_added == 0 {
        ctx.say_then_delete("No valid messages to clip :)").await?;
        return Ok(());
    }

    if let Some(sent_message) = channel_id
        .send_message(
            ctx,
            CreateMessage::new()
                .allowed_mentions(CreateAllowedMentions::new())
                .content(new_message.build()),
        )
        .await
        .trace_err_ok()
    {
        clip_state.record_sent_clip(sent_message.id);
    }

    ctx.say_then_delete("Clip made!").await.trace_err_ok();

    Ok(())
}

fn get_nice_date(timestamp: Timestamp) -> String {
    format!("<t:{}:t>", timestamp.unix_timestamp())
}
