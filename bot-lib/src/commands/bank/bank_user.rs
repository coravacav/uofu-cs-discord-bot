use super::build_history_message;
use crate::{
    data::PoiseContext,
    economy::{Bank, GambleOutcome, Standing},
    utils::SayThenDelete,
};
use color_eyre::eyre::Result;
use parking_lot::Mutex;
use poise::{
    CreateReply,
    serenity_prelude::{
        CreateActionRow, CreateButton, CreateInteractionResponse, CreateInteractionResponseMessage,
        UserId,
    },
};
use rand::RngExt;
use rustc_hash::FxHashMap;
use std::time::{Duration, Instant};

const PER_USER_INCOME_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TRACKED_INCOME_USERS: usize = 2_048;

struct IncomeUserState {
    last_claim: Instant,
    bonus: i64,
}

#[derive(Default)]
pub struct BankIncomeState {
    users: Mutex<FxHashMap<UserId, IncomeUserState>>,
}

impl BankIncomeState {
    /// Checks income cooldown and returns the bonus amount if the claim is allowed.
    ///
    /// Preserves original behavior: attempting to claim while on cooldown resets the timer.
    fn try_claim(&self, user_id: UserId) -> Option<i64> {
        let now = Instant::now();
        let mut users = self.users.lock();
        if users.len() >= MAX_TRACKED_INCOME_USERS {
            users.retain(|_, state| state.last_claim.elapsed() < Duration::from_secs(60 * 60 * 24));
        }

        match users.get_mut(&user_id) {
            Some(state) => {
                let prev = state.last_claim;
                state.last_claim = now;
                if prev.elapsed() < PER_USER_INCOME_TIMEOUT {
                    return None;
                }
                state.bonus += 1;
                Some(state.bonus)
            }
            None => {
                users.insert(
                    user_id,
                    IncomeUserState {
                        last_claim: now,
                        bonus: 0,
                    },
                );
                Some(0)
            }
        }
    }

    fn reset_bonus(&self, user_id: UserId) {
        if let Some(state) = self.users.lock().get_mut(&user_id) {
            state.bonus = 0;
        }
    }
}

/// Earn, gamble and inspect your KingFisher coins
#[poise::command(
    slash_command,
    subcommands("balance", "income", "gamble", "history", "leaderboard", "casino")
)]
pub async fn bank(_ctx: PoiseContext<'_>) -> Result<()> {
    Ok(())
}

/// What's my balance?
#[poise::command(slash_command, ephemeral = true)]
pub async fn balance(ctx: PoiseContext<'_>) -> Result<()> {
    ctx.say_then_delete(format!(
        "Your balance is {}",
        Bank::get(&ctx.data().db, ctx.author().id).await?.balance
    ))
    .await?;

    Ok(())
}

/// Get some income (5 coins, once per minute, bonus if you repeat without gambling)
#[poise::command(slash_command, ephemeral = true)]
pub async fn income(ctx: PoiseContext<'_>) -> Result<()> {
    let user_id = ctx.author().id;

    let Some(bonus_amount) = ctx.data().bank_income.try_claim(user_id) else {
        ctx.say_then_delete("Federal law requires you calm down")
            .await?;
        return Ok(());
    };

    let account = Bank::change(
        &ctx.data().db,
        user_id,
        5 + bonus_amount,
        String::from("Income"),
    )
    .await?;

    ctx.say_then_delete(format!(
        "Paycheck deposited{}! Your new balance is {}",
        if bonus_amount > 0 {
            format!(" with a bonus of {bonus_amount}")
        } else {
            String::new()
        },
        account.balance
    ))
    .await?;

    Ok(())
}

/// Gamble. KingFisher skims 1 coin no matter what.
#[poise::command(slash_command, ephemeral = true)]
pub async fn gamble(
    ctx: PoiseContext<'_>,
    #[description = "Amount to gamble"] amount: i64,
    #[description = "Odds of success, between 0 and 1"] odds_of_success: f64,
) -> Result<()> {
    let user_id = ctx.author().id;

    ctx.data().bank_income.reset_bonus(user_id);

    if amount <= 0 {
        ctx.say_then_delete("Trying to gamble negative money? No.")
            .await?;
        return Ok(());
    }

    if !(0.0..=1.0).contains(&odds_of_success) {
        ctx.say_then_delete("Gambling is only allowed for the literate")
            .await?;
        return Ok(());
    }

    let winnings = (amount as f64 / odds_of_success).round() as i64 - 1 - amount;
    let won = rand::rng().random_bool(odds_of_success);

    let outcome = Bank::settle_gamble(
        &ctx.data().db,
        user_id,
        amount,
        won,
        winnings,
        format!("Gamble for {amount} at odds {odds_of_success}"),
    )
    .await?;

    match outcome {
        GambleOutcome::InsufficientFunds { balance } => {
            ctx.say_then_delete(format!("You don't have enough money! You have ${balance}"))
                .await?;
        }
        GambleOutcome::Settled { won, balance } => {
            ctx.say_then_delete(format!(
                "You {}! Your new balance is {}",
                if won { "won" } else { "lost" },
                balance
            ))
            .await?;
        }
    }

    Ok(())
}

/// Inspect your own history
#[poise::command(slash_command, ephemeral = true)]
pub async fn history(ctx: PoiseContext<'_>) -> Result<()> {
    let author = ctx.author().id;

    let Some(history) = Bank::get_history(&ctx.data().db, author).await? else {
        ctx.say_then_delete("No history found for that user")
            .await?;
        return Ok(());
    };

    ctx.say_then_delete(build_history_message(history.into_iter(), author))
        .await?;

    Ok(())
}

/// Deliberately anonymous: other people are only ever shown as a balance.
fn build_standing_message(standing: Option<Standing>) -> String {
    let Some(Standing {
        place,
        tied,
        balance,
        above,
        below,
    }) = standing
    else {
        return String::from("You don't have an account yet, get one with `/bank income`");
    };

    let tied = if tied { " (tied)" } else { "" };
    let above = above.map_or_else(
        || String::from("Nobody is above you"),
        |balance| format!("Next above you: {balance}"),
    );
    let below = below.map_or_else(
        || String::from("Nobody is below you"),
        |balance| format!("Next below you: {balance}"),
    );

    format!("### Your place: #{place}{tied}\n{above}\n**Your balance: {balance}**\n{below}")
}

/// See your place on the leaderboard and the balances right above and below you
#[poise::command(slash_command, ephemeral = true)]
pub async fn leaderboard(ctx: PoiseContext<'_>) -> Result<()> {
    let standing = Bank::standing(&ctx.data().db, ctx.author().id).await?;

    ctx.say(build_standing_message(standing)).await?;

    Ok(())
}

/// Start the casino games
#[poise::command(slash_command, ephemeral = true)]
pub async fn casino(ctx: PoiseContext<'_>) -> Result<()> {
    // create a menu to pick the game

    let msg = ctx
        .send(
            CreateReply::default()
                .content("Pick a game")
                .components(vec![CreateActionRow::Buttons(vec![
                    CreateButton::new("Test button").label("WOWIE"),
                ])]),
        )
        .await?;

    let msg = msg.into_message().await?;
    let interaction = msg
        .await_component_interaction(ctx)
        .timeout(Duration::from_secs(10))
        .await;

    match interaction {
        Some(interaction) => {
            interaction
                .create_response(
                    ctx,
                    CreateInteractionResponse::UpdateMessage(
                        CreateInteractionResponseMessage::new()
                            .content("Done")
                            .components(vec![CreateActionRow::Buttons(vec![
                                CreateButton::new("IT WORKED").label("IT WORKED"),
                            ])]),
                    ),
                )
                .await?;

            tokio::time::sleep(Duration::from_millis(500)).await;

            interaction.delete_response(ctx).await.ok();
        }
        _ => {
            msg.delete(ctx).await.ok();
            return Ok(());
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::build_standing_message;
    use crate::economy::Standing;

    #[test]
    fn standing_message_covers_neighbours_ties_and_missing_account() {
        assert_eq!(
            build_standing_message(Some(Standing {
                place: 2,
                tied: true,
                balance: 50,
                above: Some(80),
                below: Some(-3),
            })),
            "### Your place: #2 (tied)\nNext above you: 80\n**Your balance: 50**\nNext below you: -3"
        );
        assert_eq!(
            build_standing_message(Some(Standing {
                place: 1,
                tied: false,
                balance: 50,
                above: None,
                below: None,
            })),
            "### Your place: #1\nNobody is above you\n**Your balance: 50**\nNobody is below you"
        );
        assert!(build_standing_message(None).contains("/bank income"));
    }
}
