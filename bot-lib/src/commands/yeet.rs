use crate::{
    data::{PoiseContext, State},
    economy::YeetLeaderboard,
    utils::{ForwardRefToTracing, GetRelativeTimestamp, MentionableExt, TimeoutExt},
};
use color_eyre::eyre::{OptionExt, Result, WrapErr};
use itertools::Itertools;
use parking_lot::Mutex;
use poise::CreateReply;
use poise::serenity_prelude::{
    ChannelId, Context, CreateAllowedMentions, CreateMessage, EditMember, EditMessage, GuildId,
    Member, Mentionable, Message, MessageBuilder, MessageId, ReactionType, User, UserId,
};
use rand::RngExt;
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    num::Saturating,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    join,
    sync::Notify,
    time::{interval, sleep},
};
use tokio_stream::wrappers::IntervalStream;

#[derive(Clone)]
pub struct YeetContext {
    yeeter: UserId,
    victim: UserId,
    guild_id: GuildId,
    channel_id: ChannelId,
    start_time: Instant,
    is_yeet_amongus_easter_egg: bool,
}

impl YeetContext {
    fn new(
        yeeter: UserId,
        victim: UserId,
        guild_id: GuildId,
        channel_id: ChannelId,
        is_yeet_amongus_easter_egg: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            yeeter,
            victim,
            guild_id,
            channel_id,
            start_time: Instant::now(),
            is_yeet_amongus_easter_egg,
        })
    }
}

/// A timeout applied by a yeet. Only those tracked in [`YeetState`] can be yoinked.
#[derive(Clone)]
struct YeetTimeout {
    end: jiff::Timestamp,
    /// Tells the yeet announcement to stop promising a return time.
    yoinked: Arc<Notify>,
}

impl YeetTimeout {
    fn new(end: jiff::Timestamp) -> Self {
        Self {
            end,
            yoinked: Arc::new(Notify::new()),
        }
    }
}

/// Someone and the server they are timed out in.
type YoinkTarget = (GuildId, UserId);

struct YoinkContext {
    target: YoinkTarget,
    timeout: YeetTimeout,
}

enum ActiveVote {
    Yeet(Arc<YeetContext>),
    Yoink(YoinkContext),
}

pub const YEET_DEFAULT_OPPORTUNITIES: Saturating<usize> = Saturating(3);
pub const YEET_REQUIRED_REACTION_COUNT: u64 = 6;
pub const YEET_NO_REACTION: char = '❌';
pub const YEET_YES_REACTION: char = '✅';
pub const YEET_DURATION_SECONDS: u64 = 300;
pub const YEET_REFRESH_CHARGE_SECONDS: u64 = 3600;
pub const YEET_VOTING_SECONDS: u64 = 90;
pub const YEET_PARRY_SECONDS: u64 = 5;
pub const YEET_PARRY_COOLDOWN_SECONDS: u64 = 60;
/// Allows for rounding when comparing the ends of timeouts.
const YEET_TIMEOUT_TOLERANCE_MILLIS: u64 = 1;
const FASTEST_YEETS_SHOWN: u32 = 10;
const MAX_MESSAGE_CHARS: usize = 2000;
const STARBOARD_EXCLUSION_TTL: Duration = Duration::from_secs(60 * 60 * 24 * 7);

pub struct YeetState {
    active_votes: Mutex<FxHashMap<MessageId, ActiveVote>>,
    yeet_timeouts: Mutex<FxHashMap<YoinkTarget, YeetTimeout>>,
    yoink_targets: Mutex<FxHashSet<YoinkTarget>>,
    starboard_exclusions: Mutex<FxHashMap<MessageId, Instant>>,
    opportunities: Mutex<Saturating<usize>>,
    parries: Mutex<FxHashMap<UserId, (Instant, u64)>>,
}

impl Default for YeetState {
    fn default() -> Self {
        Self {
            active_votes: Mutex::new(FxHashMap::default()),
            yeet_timeouts: Mutex::new(FxHashMap::default()),
            yoink_targets: Mutex::new(FxHashSet::default()),
            starboard_exclusions: Mutex::new(FxHashMap::default()),
            opportunities: Mutex::new(YEET_DEFAULT_OPPORTUNITIES),
            parries: Mutex::new(FxHashMap::default()),
        }
    }
}

impl YeetState {
    fn consume_opportunity(&self) -> bool {
        let mut yeet_opportunities = self.opportunities.lock();

        if yeet_opportunities.0 > 0 {
            *yeet_opportunities -= 1;
            true
        } else {
            false
        }
    }

    fn recharge_opportunity(&self) {
        let mut yeet_opportunities = self.opportunities.lock();
        *yeet_opportunities += 1;
        *yeet_opportunities = yeet_opportunities.min(YEET_DEFAULT_OPPORTUNITIES);
    }

    pub fn is_starboard_excluded(&self, message_id: MessageId) -> bool {
        self.starboard_exclusions.lock().contains_key(&message_id)
    }

    fn exclude_from_starboard(&self, message_id: MessageId) {
        let mut exclusions = self.starboard_exclusions.lock();
        exclusions.retain(|_, recorded_at| recorded_at.elapsed() < STARBOARD_EXCLUSION_TTL);
        exclusions.insert(message_id, Instant::now());
    }

    fn record_parry(&self, user_id: UserId) {
        let mut parries = self.parries.lock();
        let cooldown = Duration::from_secs(YEET_PARRY_COOLDOWN_SECONDS);
        parries.retain(|_, (last_time, _)| last_time.elapsed() < cooldown);
        parries
            .entry(user_id)
            .and_modify(|(last_time, attempts)| {
                if last_time.elapsed() < cooldown {
                    *attempts += 1;
                } else {
                    *last_time = Instant::now();
                    *attempts = 0;
                }
            })
            .or_insert((Instant::now(), 0));
    }

    fn track_yeet_timeout(&self, target: YoinkTarget, timeout: YeetTimeout) {
        let now = jiff::Timestamp::now();
        let mut timeouts = self.yeet_timeouts.lock();
        timeouts.retain(|_, timeout| timeout.end > now);
        timeouts.insert(target, timeout);
    }

    /// Stops tracking the yeet ending at `end`, but keeps a newer one.
    fn forget_yeet_timeout(&self, target: YoinkTarget, end: jiff::Timestamp) {
        let mut timeouts = self.yeet_timeouts.lock();
        if timeouts
            .get(&target)
            .is_some_and(|timeout| timeout.end == end)
        {
            timeouts.remove(&target);
        }
    }

    fn active_yeet_timeout(&self, target: YoinkTarget) -> Option<YeetTimeout> {
        self.yeet_timeouts
            .lock()
            .get(&target)
            .filter(|timeout| timeout.end > jiff::Timestamp::now())
            .cloned()
    }

    /// Returns false if there is already a yoink vote for this target.
    fn claim_yoink(&self, target: YoinkTarget) -> bool {
        self.yoink_targets.lock().insert(target)
    }

    fn release_yoink(&self, target: YoinkTarget) {
        self.yoink_targets.lock().remove(&target);
    }

    fn consume_parry(&self, parrier: UserId) -> bool {
        let current_instant = Instant::now();
        self.parries
            .lock()
            .remove(&parrier)
            .is_some_and(|(parry_time, attempts)| {
                current_instant.duration_since(parry_time).as_secs() < YEET_PARRY_SECONDS
                    && attempts == 0
            })
    }
}

fn create_yeet_message(
    yeeter: &User,
    victim: &User,
    ctx: &Context,
    channel_id: ChannelId,
    is_yeet_amongus_easter_egg: bool,
) -> Result<CreateMessage> {
    let time = (jiff::Timestamp::now() + Duration::from_secs(YEET_VOTING_SECONDS))
        .discord_relative_timestamp();

    let message_content = if is_yeet_amongus_easter_egg {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            meeting_message(ctx, channel_id).await.ok();
        });

        MessageBuilder::new()
            .push("Is ")
            .mention(victim)
            .push("the impostor?\n")
            .push(format!(
                "Or, vote {YEET_NO_REACTION} to yeet the author: ||"
            ))
            .mention(yeeter)
            .push("||\n")
            .push("Otherwise, this will be deleted ")
            .push(time)
            .build()
    } else {
        MessageBuilder::new()
            .push("Do you want to yeet ")
            .mention(victim)
            .push(format!(
                "? ({YEET_REQUIRED_REACTION_COUNT} {YEET_YES_REACTION}'s needed)\n",
            ))
            .push(format!(
                "Or, vote {YEET_NO_REACTION} to yeet the author: ||"
            ))
            .mention(yeeter)
            .push("||\n")
            .push("Otherwise, this will be deleted ")
            .push(time)
            .build()
    };

    Ok(CreateMessage::new()
        .content(message_content)
        .reactions([YEET_YES_REACTION, YEET_NO_REACTION]))
}

async fn meeting_message(ctx: Context, channel_id: ChannelId) -> Result<()> {
    let message = channel_id
        .send_message(
            &ctx,
            CreateMessage::new().content(
                "https://tenor.com/view/emergency-meeting-among-us-meeting-discuss-gif-18383222",
            ),
        )
        .await?;

    tokio::spawn(async move {
        sleep(Duration::from_secs(5)).await;
        message.delete(ctx).await.trace_err_ok();
    });

    Ok(())
}

pub async fn can_yeet(ctx: PoiseContext<'_>, victim: &User, guild_id: GuildId) -> Result<bool> {
    let react_role_id = ctx.data().config().ids.bot_react_role_id;

    if !victim.has_role(ctx, guild_id, react_role_id).await? {
        ctx.say("You can't yeet a non reactme user!").await?;
        return Ok(false);
    }

    if !ctx.data().yeet.consume_opportunity() {
        ctx.say("No more yeet opportunities available").await?;
        return Ok(false);
    }

    Ok(true)
}

/// Yeet a user if you get 6 yay votes, get yeeted yourself if they vote nay
#[poise::command(slash_command, rename = "yeet", ephemeral = true, guild_only)]
pub async fn yeet(ctx: PoiseContext<'_>, victim: User) -> Result<()> {
    // Acknowledge before the role lookup, message send, and reaction API calls
    // so Discord's 3-second interaction deadline cannot expire before `ctx.say`.
    ctx.defer_ephemeral().await?;

    let yeeter = ctx.author();
    let guild_id = ctx.guild().ok_or_eyre("Couldn't get guild")?.id;
    let channel_id = ctx.channel_id();

    if !can_yeet(ctx, &victim, guild_id).await? {
        return Ok(());
    }

    let is_yeet_amongus_easter_egg = rand::rng().random_bool(0.02);

    let msg = create_yeet_message(
        yeeter,
        &victim,
        ctx.serenity_context(),
        channel_id,
        is_yeet_amongus_easter_egg,
    )?;

    let msg = match channel_id.send_message(ctx, msg).await {
        Ok(msg) => msg,
        Err(error) => {
            ctx.data().yeet.recharge_opportunity();
            ctx.say("Couldn't send message announcing yeeting").await?;
            return Err(error).wrap_err("Couldn't send message announcing yeeting");
        }
    };

    let vote = ActiveVote::Yeet(YeetContext::new(
        yeeter.id,
        victim.id,
        guild_id,
        channel_id,
        is_yeet_amongus_easter_egg,
    ));
    start_vote(ctx, msg, vote, Duration::from_secs(YEET_VOTING_SECONDS));

    ctx.say("Yeeting started!").await?;

    Ok(())
}

/// Tracks a posted vote, and deletes it if it hasn't passed after `voting_time`.
fn start_vote(ctx: PoiseContext<'_>, msg: Message, vote: ActiveVote, voting_time: Duration) {
    let state = Arc::clone(ctx.data());
    state.yeet.active_votes.lock().insert(msg.id, vote);
    state.yeet.exclude_from_starboard(msg.id);

    let ctx = ctx.serenity_context().clone();
    tokio::spawn(async move {
        sleep(voting_time).await;

        let Some(vote) = state.yeet.active_votes.lock().remove(&msg.id) else {
            return;
        };

        let _ = msg.delete(&ctx).await;

        match vote {
            ActiveVote::Yeet(yeet_context) => {
                if yeet_context.is_yeet_amongus_easter_egg {
                    easter_egg_failure(&ctx, msg.channel_id).await.ok();
                }
            }
            ActiveVote::Yoink(yoink_context) => state.yeet.release_yoink(yoink_context.target),
        }
    });
}

async fn easter_egg_failure(ctx: &Context, channel_id: ChannelId) -> Result<()> {
    channel_id
        .send_message(
            ctx,
            CreateMessage::new().content(
                "https://cdn.discordapp.com/attachments/1065374082373271655/1286171602525880350/No_one_was_ejected.gif?ex=66ecf025&is=66eb9ea5&hm=ea740fe207b75c6c27852bae83e9724377cfe08d5f523653bf0c6b3cf82b7232&",
            ),
        )
        .await
        .ok();

    Ok(())
}

pub async fn update_interval(state: State) {
    use futures::StreamExt;

    // Every 1 hour, add a yeet opportunity up to the default.
    IntervalStream::new(interval(Duration::from_secs(YEET_REFRESH_CHARGE_SECONDS)))
        .for_each(|_| async {
            state.yeet.recharge_opportunity();
        })
        .await
}

async fn get_unique_non_kingfisher_voters(
    ctx: Context,
    channel_id: ChannelId,
    message_id: MessageId,
    reaction: impl Into<ReactionType>,
) -> Result<Arc<[UserId]>> {
    let kingfisher_id = ctx.cache.current_user().id;

    Ok(channel_id
        .reaction_users(ctx, message_id, reaction, None, None)
        .await?
        .into_iter()
        .filter(|user| user.id != kingfisher_id)
        .map(|user| user.id)
        .collect())
}

async fn fail_to_yeet_after_vote(
    ctx: Context,
    yeet_context: &YeetContext,
    shooters: &[UserId],
    target: &UserId,
) -> Result<()> {
    if yeet_context.is_yeet_amongus_easter_egg {
        easter_egg_failure(&ctx, yeet_context.channel_id).await?;
    } else {
        yeet_context
            .channel_id
            .send_message(
                ctx,
                CreateMessage::new().content(format!(
                    "Sorry {}, but I couldn't yeet {}. Shame them publicly instead.",
                    shooters.mention_all(),
                    target.mention()
                )),
            )
            .await?;
    }

    Ok(())
}

async fn successful_yeet(
    ctx: Context,
    yeet_context: &YeetContext,
    shooters: &[UserId],
    target: &UserId,
    duration: Duration,
    timeout: YeetTimeout,
) -> Result<()> {
    if yeet_context.is_yeet_amongus_easter_egg {
        yeet_context
            .channel_id
            .send_message(
                &ctx,
                CreateMessage::new()
                    .content("https://tenor.com/view/among-us-ejected-impostor-gif-19787031"),
            )
            .await?;
    }

    let verb = if yeet_context.is_yeet_amongus_easter_egg {
        "ejected"
    } else {
        "yeeted"
    };

    let mut message_handle = yeet_context
        .channel_id
        .send_message(
            &ctx,
            CreateMessage::new().content(format!(
                "User {} has been {} in {} seconds! They will return {}\nBrought to you by: {}",
                target.mention(),
                verb,
                format_yeet_time(duration),
                timeout.end.discord_relative_timestamp(),
                shooters.mention_all(),
            )),
        )
        .await?;

    let was_yoinked = tokio::time::timeout(
        Duration::from_secs(YEET_DURATION_SECONDS - 1),
        timeout.yoinked.notified(),
    )
    .await
    .is_ok();

    message_handle
        .edit(
            ctx,
            EditMessage::new().content(format!(
                "User {} was {} in {} seconds{}\nBrought to you by: {}",
                target.mention(),
                verb,
                format_yeet_time(duration),
                if was_yoinked {
                    ", then yoinked back"
                } else {
                    ""
                },
                shooters.mention_all()
            )),
        )
        .await?;

    Ok(())
}

/// Which sides of a vote reached the required count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoteResult {
    Yay,
    Nay,
    Both,
}

fn vote_result(yays: u64, nays: u64) -> Option<VoteResult> {
    match (
        yays >= YEET_REQUIRED_REACTION_COUNT,
        nays >= YEET_REQUIRED_REACTION_COUNT,
    ) {
        (true, true) => Some(VoteResult::Both),
        (true, false) => Some(VoteResult::Yay),
        (false, true) => Some(VoteResult::Nay),
        (false, false) => None,
    }
}

/// Counts the votes on a message, including KingFisher's own.
fn count_votes(message: &Message) -> (u64, u64) {
    let mut yays = 0;
    let mut nays = 0;

    for reaction in &message.reactions {
        if let ReactionType::Unicode(emoji) = &reaction.reaction_type {
            match emoji.chars().next() {
                Some(YEET_YES_REACTION) => {
                    yays += reaction.count;
                }
                Some(YEET_NO_REACTION) => {
                    nays += reaction.count;
                }
                _ => {}
            }
        }
    }

    (yays, nays)
}

#[derive(Debug, PartialEq, Eq)]
struct YeetOutcome {
    targets: Vec<UserId>,
    shooters: Vec<UserId>,
    parried: bool,
}

/// Decides who gets yeeted, and by whom.
///
/// `parry_ready` is whether the party that lost the vote had a valid parry: the
/// yeeter for [`VoteResult::Nay`], the victim otherwise. Voting against yourself
/// forfeits the parry, and nobody can parry when both sides reach the threshold.
fn decide_yeet(
    yeeter: UserId,
    victim: UserId,
    result: VoteResult,
    parry_ready: bool,
    yay: &[UserId],
    nay: &[UserId],
) -> YeetOutcome {
    let (loser, winner, voters, opposing_voters) = match result {
        VoteResult::Yay => (victim, yeeter, yay, nay),
        VoteResult::Nay => (yeeter, victim, nay, yay),
        VoteResult::Both => {
            return YeetOutcome {
                // Someone who yeets themselves is only one target.
                targets: [victim, yeeter].into_iter().unique().collect(),
                shooters: yay.iter().chain(nay).unique().copied().collect(),
                parried: false,
            };
        }
    };

    if parry_ready && !voters.contains(&loser) {
        YeetOutcome {
            targets: vec![winner],
            shooters: opposing_voters
                .iter()
                .copied()
                .chain(Some(loser))
                .unique()
                .collect(),
            parried: true,
        }
    } else {
        YeetOutcome {
            targets: vec![loser],
            shooters: voters.to_vec(),
            parried: false,
        }
    }
}

// Handle a reaction
pub async fn handle_yeeting(ctx: &Context, data: &State, message: &Message) -> Result<()> {
    let (yays, nays) = count_votes(message);
    let Some(result) = vote_result(yays, nays) else {
        return Ok(());
    };

    let vote = {
        let mut active_votes = data.yeet.active_votes.lock();
        // Only ✅ counts for a yoink.
        if result == VoteResult::Nay
            && matches!(active_votes.get(&message.id), Some(ActiveVote::Yoink(_)))
        {
            return Ok(());
        }
        active_votes.remove(&message.id)
    };

    match vote {
        Some(ActiveVote::Yeet(yeet_context)) => {
            finish_yeet(ctx, data, message, yeet_context, result).await
        }
        Some(ActiveVote::Yoink(yoink_context)) => {
            let finished = finish_yoink(ctx, &data.yeet, message, &yoink_context).await;
            data.yeet.release_yoink(yoink_context.target);
            finished
        }
        None => Ok(()),
    }
}

async fn finish_yeet(
    ctx: &Context,
    data: &State,
    message: &Message,
    yeet_context: Arc<YeetContext>,
    result: VoteResult,
) -> Result<()> {
    let duration = yeet_context.start_time.elapsed();
    let (yeeter, victim) = (yeet_context.yeeter, yeet_context.victim);
    let parry_ready = data.yeet.consume_parry(match result {
        VoteResult::Nay => yeeter,
        VoteResult::Yay | VoteResult::Both => victim,
    });

    let channel_id = message.channel_id;
    let guild_id = yeet_context.guild_id;
    let message_id = message.id;

    // These are costly API calls.
    let (yay, nay) = join!(
        tokio::spawn({
            let ctx = ctx.clone();
            async move {
                get_unique_non_kingfisher_voters(ctx, channel_id, message_id, YEET_YES_REACTION)
                    .await
                    .trace_err_ok()
            }
        }),
        tokio::spawn({
            let ctx = ctx.clone();
            async move {
                get_unique_non_kingfisher_voters(ctx, channel_id, message_id, YEET_NO_REACTION)
                    .await
                    .trace_err_ok()
            }
        })
    );

    let (Ok(Some(yay)), Ok(Some(nay))) = (yay, nay) else {
        tracing::error!("Yeet failure in counting? This should never happen");
        return Ok(());
    };

    // Delete the voting message
    tokio::spawn({
        let ctx = ctx.clone();
        async move {
            channel_id.delete_message(ctx, message_id).await.ok();
        }
    });

    let YeetOutcome {
        targets,
        shooters,
        parried,
    } = decide_yeet(yeeter, victim, result, parry_ready, &yay, &nay);
    let shooters: Arc<[UserId]> = shooters.into();

    let announcement = match (result, parried) {
        (VoteResult::Both, _) if targets.len() > 1 => Some(
            "Whoops. Discord decided to be bad and didn't allow KingFisher to yeet only one. How about two? :)"
                .to_owned(),
        ),
        (VoteResult::Yay, true) => Some(format!(
            "{} has successfully parried the yeet! Take that {}!",
            victim.mention(),
            yeeter.mention()
        )),
        (VoteResult::Nay, true) => Some(format!(
            "{} has successfully parried their own yeet backfiring! Take that {}!",
            yeeter.mention(),
            victim.mention()
        )),
        _ => None,
    };

    if let Some(announcement) = announcement {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            channel_id
                .send_message(ctx, CreateMessage::new().content(announcement))
                .await
                .ok();
        });
    }

    for target in targets {
        let shooters = shooters.clone();

        tokio::spawn({
            let ctx = ctx.clone();
            let data = Arc::clone(data);
            let yeet_context = yeet_context.clone();
            async move {
                match apply_yeet(&ctx, &data.yeet, (guild_id, target)).await {
                    Ok(AppliedYeet::TimedOut(timeout)) => {
                        YeetLeaderboard::increment(&data.db, target)
                            .await
                            .trace_err_ok();
                        YeetLeaderboard::record_time(&data.db, target, duration)
                            .await
                            .trace_err_ok();

                        successful_yeet(ctx, &yeet_context, &shooters, &target, duration, timeout)
                            .await
                            .trace_err_ok()
                    }

                    Ok(AppliedYeet::AlreadyLonger) => channel_id
                        .send_message(
                            ctx,
                            CreateMessage::new().content(format!(
                                "Sorry {}, but {} is already timed out for longer than a yeet.",
                                shooters.mention_all(),
                                target.mention()
                            )),
                        )
                        .await
                        .map(|_| ())
                        .trace_err_ok(),

                    Err(error) => {
                        // Expected for mods, who can't be timed out.
                        tracing::warn!(?error, %target, "Failed to yeet");
                        fail_to_yeet_after_vote(ctx, &yeet_context, &shooters, &target)
                            .await
                            .trace_err_ok()
                    }
                };
            }
        });
    }

    Ok(())
}

enum AppliedYeet {
    TimedOut(YeetTimeout),
    /// The member was left alone, since they are already timed out for longer.
    AlreadyLonger,
}

/// Times someone out for a yeet, without cutting short a timeout from elsewhere.
async fn apply_yeet(ctx: &Context, yeet: &YeetState, target: YoinkTarget) -> Result<AppliedYeet> {
    let (guild_id, user_id) = target;
    let disabled_until = fetch_disabled_until(ctx, target).await?;
    let now = jiff::Timestamp::now();
    let end = now + Duration::from_secs(YEET_DURATION_SECONDS);
    let tracked_end = yeet.active_yeet_timeout(target).map(|timeout| timeout.end);

    let plan = plan_yeet(disabled_until, tracked_end, end, now);
    if plan == YeetPlan::LeaveAlone {
        return Ok(AppliedYeet::AlreadyLonger);
    }

    let member = guild_id.timeout_until(ctx, &user_id, end).await?;

    // Track the end as Discord stored it, to tell it apart from a mod's timeout.
    match member_disabled_until(&member)? {
        Some(end) if plan == YeetPlan::Yeet => {
            let timeout = YeetTimeout::new(end);
            yeet.track_yeet_timeout(target, timeout.clone());
            Ok(AppliedYeet::TimedOut(timeout))
        }
        _ => {
            if let Some(tracked_end) = tracked_end {
                yeet.forget_yeet_timeout(target, tracked_end);
            }
            Ok(AppliedYeet::TimedOut(YeetTimeout::new(end)))
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum YeetPlan {
    /// Apply a timeout that can be yoinked.
    Yeet,
    /// Lengthen a timeout from elsewhere, which can't be yoinked.
    Extend,
    /// Keep a timeout from elsewhere that lasts at least as long as the yeet.
    LeaveAlone,
}

/// Decides what a yeet does to a member's current timeout. `tracked_end` is the
/// end of the last yeet they got, if it isn't over.
fn plan_yeet(
    disabled_until: Option<jiff::Timestamp>,
    tracked_end: Option<jiff::Timestamp>,
    yeet_end: jiff::Timestamp,
    now: jiff::Timestamp,
) -> YeetPlan {
    let Some(until) = disabled_until.filter(|until| *until > now) else {
        return YeetPlan::Yeet;
    };

    let is_from_yeet = tracked_end
        .is_some_and(|end| timeout_status(disabled_until, end, now) == TimeoutStatus::Yeeted);

    if is_from_yeet {
        YeetPlan::Yeet
    } else if until < yeet_end {
        YeetPlan::Extend
    } else {
        YeetPlan::LeaveAlone
    }
}

/// Formats how long a yeet took in seconds, like `5.007`.
fn format_yeet_time(time: Duration) -> String {
    format!("{}.{:03}", time.as_secs(), time.subsec_millis())
}

fn format_yeet_leaderboard(rankings: &[(UserId, u64)]) -> String {
    // Leaves room for the note about users that don't fit.
    const MAX_RANKING_CHARS: usize = MAX_MESSAGE_CHARS - 50;

    let total: u64 = rankings.iter().map(|(_, count)| count).sum();
    let mut message_text = format!("### Yeet leaderboard:\nTotal yeets: {total}\n");

    for (index, (user_id, count)) in rankings.iter().enumerate() {
        let entry = format!("{}: {}\t", user_id.mention(), count);
        if message_text.len() + entry.len() > MAX_RANKING_CHARS {
            message_text.push_str(&format!("\n...and {} more", rankings.len() - index));
            break;
        }
        message_text.push_str(&entry);
    }

    message_text
}

fn format_fastest_yeets(times: &[(UserId, Duration)]) -> String {
    if times.is_empty() {
        return "No yeet times recorded yet. Go yeet someone!".to_owned();
    }

    let mut message_text = String::from("### Fastest yeets:\n");
    for (index, (user_id, time)) in times.iter().enumerate() {
        message_text.push_str(&format!(
            "{}. {}: {} seconds\n",
            index + 1,
            user_id.mention(),
            format_yeet_time(*time)
        ));
    }

    message_text
}

/// Sends a leaderboard without pinging the people on it.
async fn say_leaderboard(ctx: PoiseContext<'_>, message_text: String) -> Result<()> {
    ctx.send(
        CreateReply::default()
            .content(message_text)
            .allowed_mentions(CreateAllowedMentions::new()),
    )
    .await?;

    Ok(())
}

/// See who has been yeeted the most
#[poise::command(slash_command, rename = "yeeterboard", ephemeral = true)]
pub async fn yeet_leaderboard(ctx: PoiseContext<'_>) -> Result<()> {
    let rankings = YeetLeaderboard::rankings(&ctx.data().db).await?;

    say_leaderboard(ctx, format_yeet_leaderboard(&rankings)).await
}

/// See who got yeeted the fastest
#[poise::command(slash_command, ephemeral = true)]
pub async fn fastest_yeets(ctx: PoiseContext<'_>) -> Result<()> {
    let times = YeetLeaderboard::fastest_times(&ctx.data().db, FASTEST_YEETS_SHOWN).await?;

    say_leaderboard(ctx, format_fastest_yeets(&times)).await
}

/// Parry a yeet for 5 seconds.
/// If you do it more than once a minute, it will fail :)
#[poise::command(slash_command, ephemeral = true)]
pub async fn parry(ctx: PoiseContext<'_>) -> Result<()> {
    ctx.data().yeet.record_parry(ctx.author().id);

    ctx.say("You're now parrying for the next 5 seconds")
        .await?;

    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum TimeoutStatus {
    /// The member is still serving the yeet.
    Yeeted,
    /// The member is no longer timed out.
    Over,
    /// Something else, like a mod, has since set a different timeout.
    Replaced,
}

/// Compares a member's current timeout with the one a yeet gave them.
fn timeout_status(
    disabled_until: Option<jiff::Timestamp>,
    yeet_end: jiff::Timestamp,
    now: jiff::Timestamp,
) -> TimeoutStatus {
    match disabled_until {
        Some(until) if until > now => {
            let difference = until.as_millisecond().abs_diff(yeet_end.as_millisecond());
            if difference <= YEET_TIMEOUT_TOLERANCE_MILLIS {
                TimeoutStatus::Yeeted
            } else {
                TimeoutStatus::Replaced
            }
        }
        _ => TimeoutStatus::Over,
    }
}

/// When a member's timeout ends, to the millisecond.
fn member_disabled_until(member: &Member) -> Result<Option<jiff::Timestamp>> {
    Ok(member
        .communication_disabled_until
        .map(|until| {
            jiff::Timestamp::from_millisecond(
                until.unix_timestamp() * 1000 + i64::from(until.millisecond()),
            )
        })
        .transpose()?)
}

/// Fetches when a member's timeout ends.
///
/// Skips the cache, which may not have caught up with a mod's timeout.
async fn fetch_disabled_until(
    ctx: &Context,
    (guild_id, user_id): YoinkTarget,
) -> Result<Option<jiff::Timestamp>> {
    member_disabled_until(&ctx.http.get_member(guild_id, user_id).await?)
}

/// Checks whether a yeet can still be yoinked, and stops tracking it if not.
async fn check_yeet_timeout(
    ctx: &Context,
    yeet: &YeetState,
    target: YoinkTarget,
    timeout: &YeetTimeout,
) -> Result<TimeoutStatus> {
    let disabled_until = fetch_disabled_until(ctx, target).await?;
    let status = timeout_status(disabled_until, timeout.end, jiff::Timestamp::now());

    if status != TimeoutStatus::Yeeted {
        yeet.forget_yeet_timeout(target, timeout.end);
    }

    Ok(status)
}

/// Vote to bring a yeeted user back early
#[poise::command(slash_command, ephemeral = true, guild_only)]
pub async fn yoink(
    ctx: PoiseContext<'_>,
    #[description = "Who to bring back from a yeet"] user: User,
) -> Result<()> {
    ctx.defer_ephemeral().await?;

    let guild_id = ctx.guild_id().ok_or_eyre("Couldn't get guild")?;
    let target = (guild_id, user.id);
    let yeet = &ctx.data().yeet;

    let Some(timeout) = yeet.active_yeet_timeout(target) else {
        ctx.say("They aren't yeeted right now! Only yeets can be yoinked.")
            .await?;
        return Ok(());
    };

    let status = match check_yeet_timeout(ctx.serenity_context(), yeet, target, &timeout).await {
        Ok(status) => status,
        Err(error) => {
            // Expected if they left the server.
            tracing::warn!(?error, "Failed to check who to yoink");
            ctx.say("Couldn't look them up. Are they still in the server?")
                .await?;
            return Ok(());
        }
    };

    match status {
        TimeoutStatus::Yeeted => {}
        TimeoutStatus::Over => {
            ctx.say("They're already back!").await?;
            return Ok(());
        }
        TimeoutStatus::Replaced => {
            ctx.say("Their current timeout isn't from a yeet, so it can't be yoinked.")
                .await?;
            return Ok(());
        }
    }

    if !yeet.claim_yoink(target) {
        ctx.say("There's already a vote to yoink them!").await?;
        return Ok(());
    }

    // The vote is pointless once the yeet is over.
    let remaining =
        Duration::try_from(timeout.end.duration_since(jiff::Timestamp::now())).unwrap_or_default();
    let voting_time = remaining.min(Duration::from_secs(YEET_VOTING_SECONDS));

    let message = CreateMessage::new()
        .content(format!(
            "Do you want to yoink {} back from their yeet? ({YEET_REQUIRED_REACTION_COUNT} {YEET_YES_REACTION}'s needed)\nOtherwise, this will be deleted {}",
            user.mention(),
            (jiff::Timestamp::now() + voting_time).discord_relative_timestamp(),
        ))
        .reactions([YEET_YES_REACTION]);

    let msg = match ctx.channel_id().send_message(ctx, message).await {
        Ok(msg) => msg,
        Err(error) => {
            yeet.release_yoink(target);
            ctx.say("Couldn't send message announcing yoinking").await?;
            return Err(error).wrap_err("Couldn't send message announcing yoinking");
        }
    };

    let vote = ActiveVote::Yoink(YoinkContext { target, timeout });
    start_vote(ctx, msg, vote, voting_time);

    ctx.say("Yoinking started!").await?;

    Ok(())
}

async fn finish_yoink(
    ctx: &Context,
    yeet: &YeetState,
    message: &Message,
    YoinkContext { target, timeout }: &YoinkContext,
) -> Result<()> {
    let channel_id = message.channel_id;
    let (guild_id, user_id) = *target;

    let voters =
        get_unique_non_kingfisher_voters(ctx.clone(), channel_id, message.id, YEET_YES_REACTION)
            .await;
    channel_id.delete_message(ctx, message.id).await.ok();

    let checked: Result<_> = async {
        Ok((
            voters?,
            check_yeet_timeout(ctx, yeet, *target, timeout).await?,
        ))
    }
    .await;

    let (voters, status) = match checked {
        Ok(checked) => checked,
        Err(error) => {
            channel_id
                .send_message(
                    ctx,
                    CreateMessage::new().content(format!(
                        "Something went wrong, so I couldn't yoink {}.",
                        user_id.mention()
                    )),
                )
                .await
                .trace_err_ok();
            return Err(error).wrap_err("Couldn't check a yoink vote");
        }
    };

    let announcement = match status {
        TimeoutStatus::Over => return Ok(()),
        TimeoutStatus::Replaced => format!(
            "{} can't be yoinked anymore, their timeout isn't from that yeet.",
            user_id.mention()
        ),
        TimeoutStatus::Yeeted => {
            match guild_id
                .edit_member(ctx, user_id, EditMember::new().enable_communication())
                .await
            {
                Ok(_) => {
                    yeet.forget_yeet_timeout(*target, timeout.end);
                    timeout.yoinked.notify_one();
                    format!(
                        "User {} has been yoinked back!\nBrought to you by: {}",
                        user_id.mention(),
                        voters.mention_all()
                    )
                }
                Err(error) => {
                    tracing::error!(?error, "Failed to yoink");
                    format!(
                        "Sorry {}, but I couldn't yoink {}.",
                        voters.mention_all(),
                        user_id.mention()
                    )
                }
            }
        }
    };

    channel_id
        .send_message(ctx, CreateMessage::new().content(announcement))
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const YEETER: UserId = UserId::new(1);
    const VICTIM: UserId = UserId::new(2);
    const YAY_VOTER: UserId = UserId::new(3);
    const NAY_VOTER: UserId = UserId::new(4);

    fn outcome(targets: &[UserId], shooters: &[UserId], parried: bool) -> YeetOutcome {
        YeetOutcome {
            targets: targets.to_vec(),
            shooters: shooters.to_vec(),
            parried,
        }
    }

    #[test]
    fn votes_need_the_required_count() {
        let required = YEET_REQUIRED_REACTION_COUNT;
        assert_eq!(vote_result(required - 1, required - 1), None);
        assert_eq!(vote_result(required, 1), Some(VoteResult::Yay));
        assert_eq!(vote_result(1, required), Some(VoteResult::Nay));
        assert_eq!(vote_result(required, required), Some(VoteResult::Both));
    }

    #[test]
    fn the_losing_side_is_yeeted_without_a_parry() {
        let (yay, nay) = ([YAY_VOTER], [NAY_VOTER]);
        let decide = |result| decide_yeet(YEETER, VICTIM, result, false, &yay, &nay);

        assert_eq!(decide(VoteResult::Yay), outcome(&[VICTIM], &yay, false));
        assert_eq!(decide(VoteResult::Nay), outcome(&[YEETER], &nay, false));
    }

    #[test]
    fn either_party_can_parry_onto_the_other() {
        let (yay, nay) = ([YAY_VOTER], [NAY_VOTER]);
        let decide = |result| decide_yeet(YEETER, VICTIM, result, true, &yay, &nay);

        assert_eq!(
            decide(VoteResult::Yay),
            outcome(&[YEETER], &[NAY_VOTER, VICTIM], true)
        );
        assert_eq!(
            decide(VoteResult::Nay),
            outcome(&[VICTIM], &[YAY_VOTER, YEETER], true)
        );
    }

    #[test]
    fn a_parrier_who_voted_for_the_other_party_is_credited_once() {
        assert_eq!(
            decide_yeet(
                YEETER,
                VICTIM,
                VoteResult::Nay,
                true,
                &[YEETER, YAY_VOTER],
                &[NAY_VOTER]
            ),
            outcome(&[VICTIM], &[YEETER, YAY_VOTER], true)
        );
    }

    #[test]
    fn voting_against_yourself_forfeits_the_parry() {
        let yay = [YAY_VOTER, VICTIM];
        let nay = [NAY_VOTER, YEETER];
        let decide = |result| decide_yeet(YEETER, VICTIM, result, true, &yay, &nay);

        assert_eq!(decide(VoteResult::Yay), outcome(&[VICTIM], &yay, false));
        assert_eq!(decide(VoteResult::Nay), outcome(&[YEETER], &nay, false));
    }

    #[test]
    fn both_sides_reaching_the_threshold_ignores_parries() {
        assert_eq!(
            decide_yeet(
                YEETER,
                VICTIM,
                VoteResult::Both,
                true,
                &[YAY_VOTER, NAY_VOTER],
                &[NAY_VOTER]
            ),
            outcome(&[VICTIM, YEETER], &[YAY_VOTER, NAY_VOTER], false)
        );
    }

    #[test]
    fn yeeting_yourself_is_a_single_target() {
        assert_eq!(
            decide_yeet(
                YEETER,
                YEETER,
                VoteResult::Both,
                false,
                &[YAY_VOTER],
                &[NAY_VOTER]
            ),
            outcome(&[YEETER], &[YAY_VOTER, NAY_VOTER], false)
        );
    }

    fn at_ms(millisecond: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_millisecond(millisecond).unwrap()
    }

    #[test]
    fn member_timeouts_keep_their_milliseconds() {
        let mut member = Member::default();
        assert_eq!(member_disabled_until(&member).unwrap(), None);

        member.communication_disabled_until =
            Some("2026-01-02T03:04:05.678901+00:00".parse().unwrap());
        assert_eq!(
            member_disabled_until(&member).unwrap(),
            Some("2026-01-02T03:04:05.678Z".parse().unwrap())
        );
    }

    #[test]
    fn only_the_yeet_timeout_can_be_yoinked() {
        let status = |until: Option<i64>| {
            timeout_status(until.map(at_ms), at_ms(1_200_900), at_ms(1_000_000))
        };

        assert_eq!(status(Some(1_200_900)), TimeoutStatus::Yeeted);
        assert_eq!(status(Some(1_200_899)), TimeoutStatus::Yeeted);
        assert_eq!(status(Some(1_200_901)), TimeoutStatus::Yeeted);

        assert_eq!(status(Some(1_200_898)), TimeoutStatus::Replaced);
        assert_eq!(status(Some(1_200_902)), TimeoutStatus::Replaced);
        assert_eq!(status(Some(1_200_400)), TimeoutStatus::Replaced);
        assert_eq!(status(Some(1_201_400)), TimeoutStatus::Replaced);
        assert_eq!(status(Some(90_000_000)), TimeoutStatus::Replaced);

        assert_eq!(status(Some(1_000_000)), TimeoutStatus::Over);
        assert_eq!(status(None), TimeoutStatus::Over);
    }

    #[test]
    fn yeets_only_replace_their_own_or_shorter_timeouts() {
        let plan = |until: Option<i64>, tracked: Option<i64>| {
            plan_yeet(
                until.map(at_ms),
                tracked.map(at_ms),
                at_ms(1_300_000),
                at_ms(1_000_000),
            )
        };

        // Not timed out, or no longer.
        assert_eq!(plan(None, None), YeetPlan::Yeet);
        assert_eq!(plan(Some(1_000_000), None), YeetPlan::Yeet);
        assert_eq!(plan(None, Some(1_200_000)), YeetPlan::Yeet);

        // Still serving a yeet.
        assert_eq!(plan(Some(1_200_000), Some(1_200_000)), YeetPlan::Yeet);
        assert_eq!(plan(Some(1_200_001), Some(1_200_000)), YeetPlan::Yeet);

        // Timed out by something else.
        assert_eq!(plan(Some(1_000_001), None), YeetPlan::Extend);
        assert_eq!(plan(Some(1_299_999), None), YeetPlan::Extend);
        assert_eq!(plan(Some(1_300_000), None), YeetPlan::LeaveAlone);
        assert_eq!(plan(Some(90_000_000), None), YeetPlan::LeaveAlone);

        // Timed out by something else on top of a yeet.
        assert_eq!(plan(Some(1_200_500), Some(1_200_000)), YeetPlan::Extend);
        assert_eq!(
            plan(Some(90_000_000), Some(1_200_000)),
            YeetPlan::LeaveAlone
        );
    }

    #[test]
    fn yeet_timeouts_are_tracked_per_server_until_they_end() {
        let yeet = YeetState::default();
        let target = (GuildId::new(1), VICTIM);
        let now = jiff::Timestamp::now();

        assert!(yeet.active_yeet_timeout(target).is_none());

        yeet.track_yeet_timeout(target, YeetTimeout::new(now - Duration::from_secs(1)));
        assert!(yeet.active_yeet_timeout(target).is_none());

        let end = now + Duration::from_secs(YEET_DURATION_SECONDS);
        yeet.track_yeet_timeout(target, YeetTimeout::new(end));
        assert_eq!(yeet.active_yeet_timeout(target).unwrap().end, end);
        assert!(
            yeet.active_yeet_timeout((GuildId::new(2), VICTIM))
                .is_none()
        );

        // An older yeet ending doesn't affect this one.
        yeet.forget_yeet_timeout(target, end - Duration::from_secs(60));
        assert_eq!(yeet.active_yeet_timeout(target).unwrap().end, end);

        yeet.forget_yeet_timeout(target, end);
        assert!(yeet.active_yeet_timeout(target).is_none());
    }

    #[test]
    fn only_one_yoink_vote_per_target() {
        let yeet = YeetState::default();
        let target = (GuildId::new(1), VICTIM);

        assert!(yeet.claim_yoink(target));
        assert!(!yeet.claim_yoink(target));
        assert!(yeet.claim_yoink((GuildId::new(1), YEETER)));

        yeet.release_yoink(target);
        assert!(yeet.claim_yoink(target));
    }

    #[test]
    fn yeet_leaderboard_shows_the_total_and_fits_in_a_message() {
        assert_eq!(
            format_yeet_leaderboard(&[(YEETER, 3), (VICTIM, 2)]),
            "### Yeet leaderboard:\nTotal yeets: 5\n<@1>: 3\t<@2>: 2\t"
        );

        let rankings = vec![(UserId::new(u64::MAX - 1), 1_000); 500];
        let message = format_yeet_leaderboard(&rankings);
        assert!(message.chars().count() <= MAX_MESSAGE_CHARS);
        assert!(message.contains("Total yeets: 500000"));
        assert!(message.ends_with(" more"));
    }

    #[test]
    fn fastest_yeets_are_numbered_or_explain_being_empty() {
        assert_eq!(
            format_fastest_yeets(&[]),
            "No yeet times recorded yet. Go yeet someone!"
        );
        assert_eq!(
            format_fastest_yeets(&[
                (YEETER, Duration::from_millis(5_007)),
                (VICTIM, Duration::from_millis(12_340)),
            ]),
            "### Fastest yeets:\n1. <@1>: 5.007 seconds\n2. <@2>: 12.340 seconds\n"
        );
    }
}
