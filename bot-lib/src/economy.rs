use crate::db::Database;
use color_eyre::eyre::{OptionExt, Result};
use poise::serenity_prelude::UserId;
use rusqlite::{Connection, OptionalExtension, params};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Change {
    pub amount: i64,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct BankAccount {
    pub balance: i64,
    pub changes: Vec<Change>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GambleOutcome {
    InsufficientFunds { balance: i64 },
    Settled { won: bool, balance: i64 },
}

fn load_account(conn: &Connection, user_id: u64) -> Result<Option<BankAccount>> {
    let Some(balance) = conn
        .query_row(
            "SELECT balance FROM bank_account WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .optional()?
    else {
        return Ok(None);
    };

    let changes = conn
        .prepare_cached("SELECT amount, reason FROM bank_change WHERE user_id = ?1 ORDER BY id")?
        .query_map([user_id], |row| {
            Ok(Change {
                amount: row.get(0)?,
                reason: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    Ok(Some(BankAccount { balance, changes }))
}

pub struct Bank;

impl Bank {
    pub async fn get(db: &Database, user_id: UserId) -> Result<BankAccount> {
        let user_id = u64::from(user_id);
        db.with(move |conn| Ok(load_account(conn, user_id)?.unwrap_or_default()))
            .await
    }

    pub async fn change(
        db: &Database,
        user_id: UserId,
        amount: i64,
        reason: String,
    ) -> Result<BankAccount> {
        let user_id = u64::from(user_id);
        db.with(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO bank_account (user_id, balance) VALUES (?1, ?2) \
                 ON CONFLICT (user_id) DO UPDATE SET balance = balance + excluded.balance",
                params![user_id, amount],
            )?;
            tx.execute(
                "INSERT INTO bank_change (user_id, amount, reason) VALUES (?1, ?2, ?3)",
                params![user_id, amount, reason],
            )?;
            let account =
                load_account(&tx, user_id)?.ok_or_eyre("bank account upsert left no record")?;
            tx.commit()?;
            Ok(account)
        })
        .await
    }

    /// Atomically verifies `balance >= stake` and settles a gamble inside one transaction.
    pub async fn settle_gamble(
        db: &Database,
        user_id: UserId,
        stake: i64,
        won: bool,
        winnings: i64,
        reason: String,
    ) -> Result<GambleOutcome> {
        let user_id = u64::from(user_id);
        let delta = if won { winnings } else { -stake };

        db.with(move |conn| {
            let tx = conn.transaction()?;
            let balance: i64 = tx
                .query_row(
                    "SELECT balance FROM bank_account WHERE user_id = ?1",
                    [user_id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0);

            if balance < stake {
                return Ok(GambleOutcome::InsufficientFunds { balance });
            }

            tx.execute(
                "INSERT INTO bank_account (user_id, balance) VALUES (?1, ?2) \
                 ON CONFLICT (user_id) DO UPDATE SET balance = balance + excluded.balance",
                params![user_id, delta],
            )?;
            tx.execute(
                "INSERT INTO bank_change (user_id, amount, reason) VALUES (?1, ?2, ?3)",
                params![user_id, delta, reason],
            )?;
            let new_balance: i64 = tx.query_row(
                "SELECT balance FROM bank_account WHERE user_id = ?1",
                [user_id],
                |row| row.get(0),
            )?;
            tx.commit()?;

            Ok(GambleOutcome::Settled {
                won,
                balance: new_balance,
            })
        })
        .await
    }

    pub async fn get_history(db: &Database, user_id: UserId) -> Result<Option<Vec<Change>>> {
        let user_id = u64::from(user_id);
        db.with(move |conn| Ok(load_account(conn, user_id)?.map(|account| account.changes)))
            .await
    }

    pub async fn global_rankings(db: &Database) -> Result<Vec<(UserId, BankAccount)>> {
        db.with(|conn| {
            let rankings = conn
                .prepare("SELECT user_id, balance FROM bank_account ORDER BY balance DESC")?
                .query_map([], |row| {
                    Ok((
                        UserId::new(row.get(0)?),
                        BankAccount {
                            balance: row.get(1)?,
                            changes: Vec::new(),
                        },
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rankings)
        })
        .await
    }
}

pub struct YeetLeaderboard;

impl YeetLeaderboard {
    pub async fn increment(db: &Database, user_id: UserId) -> Result<u64> {
        let user_id = u64::from(user_id);
        db.with(move |conn| {
            Ok(conn.query_row(
                "INSERT INTO yeet_score (user_id, count) VALUES (?1, 1) \
                 ON CONFLICT (user_id) DO UPDATE SET count = count + 1 \
                 RETURNING count",
                [user_id],
                |row| row.get(0),
            )?)
        })
        .await
    }

    pub async fn rankings(db: &Database) -> Result<Vec<(UserId, u64)>> {
        db.with(|conn| {
            let rankings = conn
                .prepare("SELECT user_id, count FROM yeet_score ORDER BY count DESC")?
                .query_map([], |row| Ok((UserId::new(row.get(0)?), row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rankings)
        })
        .await
    }

    pub async fn record_time(db: &Database, user_id: UserId, time: Duration) -> Result<()> {
        let user_id = u64::from(user_id);
        let duration_ms = u64::try_from(time.as_millis())?;
        db.with(move |conn| {
            conn.execute(
                "INSERT INTO yeet_time (user_id, duration_ms) VALUES (?1, ?2)",
                params![user_id, duration_ms],
            )?;
            Ok(())
        })
        .await
    }

    /// Each user's shortest time to be yeeted, fastest first.
    pub async fn fastest_times(db: &Database, limit: u32) -> Result<Vec<(UserId, Duration)>> {
        db.with(move |conn| {
            let times = conn
                .prepare(
                    "SELECT user_id, MIN(duration_ms) AS fastest_ms FROM yeet_time \
                     GROUP BY user_id ORDER BY fastest_ms, MIN(id) LIMIT ?1",
                )?
                .query_map([limit], |row| {
                    Ok((UserId::new(row.get(0)?), Duration::from_millis(row.get(1)?)))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(times)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::{Bank, GambleOutcome, YeetLeaderboard};
    use crate::db::Database;
    use poise::serenity_prelude::UserId;
    use std::time::Duration;

    #[tokio::test]
    async fn fastest_times_rank_each_users_best() {
        let db = Database::open_in_memory().unwrap();
        assert!(
            YeetLeaderboard::fastest_times(&db, 10)
                .await
                .unwrap()
                .is_empty()
        );

        for (user, ms) in [(1, 9_000), (2, 4_007), (1, 3_500), (3, 60_000), (1, 5_000)] {
            YeetLeaderboard::record_time(&db, UserId::new(user), Duration::from_millis(ms))
                .await
                .unwrap();
        }

        assert_eq!(
            YeetLeaderboard::fastest_times(&db, 2).await.unwrap(),
            [
                (UserId::new(1), Duration::from_millis(3_500)),
                (UserId::new(2), Duration::from_millis(4_007)),
            ]
        );
    }

    #[tokio::test]
    async fn economy_is_persisted_and_ranked() {
        let db = Database::open_in_memory().unwrap();
        let first = UserId::new(1);
        let second = UserId::new(2);

        assert_eq!(Bank::get(&db, first).await.unwrap().balance, 0);
        assert_eq!(
            Bank::change(&db, first, 5, "income".to_owned())
                .await
                .unwrap()
                .balance,
            5
        );
        assert_eq!(
            Bank::settle_gamble(&db, first, 10, false, 0, "too big".to_owned())
                .await
                .unwrap(),
            GambleOutcome::InsufficientFunds { balance: 5 }
        );
        assert_eq!(
            Bank::settle_gamble(&db, first, 2, false, 0, "gamble".to_owned())
                .await
                .unwrap(),
            GambleOutcome::Settled {
                won: false,
                balance: 3,
            }
        );
        Bank::change(&db, second, 8, "income".to_owned())
            .await
            .unwrap();

        let history = Bank::get_history(&db, first).await.unwrap().unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].amount, -2);

        let rankings = Bank::global_rankings(&db).await.unwrap();
        assert_eq!(rankings[0].0, second);
        assert_eq!(rankings[1].0, first);

        assert_eq!(YeetLeaderboard::increment(&db, first).await.unwrap(), 1);
        assert_eq!(YeetLeaderboard::increment(&db, first).await.unwrap(), 2);
        assert_eq!(YeetLeaderboard::increment(&db, second).await.unwrap(), 1);
        assert_eq!(YeetLeaderboard::rankings(&db).await.unwrap()[0], (first, 2));
    }
}
