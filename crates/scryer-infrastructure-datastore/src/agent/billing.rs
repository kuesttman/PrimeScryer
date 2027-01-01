use super::*;

const USD: f64 = PRICE_SCALE * PRICE_SCALE;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub monthly_usd: f64,
    pub user_usd: f64,
    pub conversation_usd: f64,
    pub tool_turns: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub input: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub output: i64,
    pub known: bool,
}

#[derive(Clone, Debug)]
pub struct MonthlyUsage {
    pub engine_id: String,
    pub month: String,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
}

/// Consumed exactly once. An interrupted request leaves its conservative
/// charge and unknown usage in the same ledger a completed request uses.
#[derive(Debug)]
pub struct Reservation {
    pub month: String,
    user: String,
    conversation: Option<String>,
    engine_id: String,
    prices: [i64; 4],
    cost: i64,
    input: i64,
    output: i64,
}

impl Usage {
    fn cost(self, prices: [i64; 4]) -> Result<i64> {
        [self.input, self.cache_read, self.cache_write, self.output]
            .into_iter()
            .zip(prices)
            .try_fold(0i64, |total, (n, p)| {
                if n >= 0 {
                    total.checked_add(n.checked_mul(p)?)
                } else {
                    None
                }
            })
            .ok_or(StoreError::Invalid)
    }
}

const LIMIT_FIELDS: &str =
    "SELECT monthly, per_user, per_conversation, tool_turns FROM ps_agent_limits WHERE id=1";

// Every change to pricing, limits or counters is serialized with admission.
// The SQLite writer gate covers the transaction. On PostgreSQL lock the
// singleton before inspecting the counters in a fresh statement snapshot.
pub(super) async fn lock_limits(tx: &mut SqlTx<'_>) -> AppResult<SqlRow> {
    let sql = if matches!(tx, SqlTx::Postgres(_)) {
        format!("{LIMIT_FIELDS} FOR UPDATE")
    } else {
        LIMIT_FIELDS.to_owned()
    };
    Sql::fetch_optional(SqlExec::Tx(tx), &sql, &[])
        .await?
        .ok_or_else(|| AppError::Repository("Agent limits row missing".into()))
}

impl AgentStore {
    pub async fn limits(&self) -> Result<Limits> {
        let row = Sql::fetch_optional(self.db.read_exec(), LIMIT_FIELDS, &[])
            .await?
            .ok_or(StoreError::Unavailable)?;
        Ok(Limits {
            monthly_usd: row.i64("monthly")? as f64 / USD,
            user_usd: row.i64("per_user")? as f64 / USD,
            conversation_usd: row.i64("per_conversation")? as f64 / USD,
            tool_turns: row.i32("tool_turns")?,
        })
    }

    pub async fn save_limits(&self, limits: Limits) -> Result<Limits> {
        let amounts = [limits.monthly_usd, limits.user_usd, limits.conversation_usd];
        if amounts.iter().any(|&v| !(0.0..=1_000_000.).contains(&v))
            || !(1..=32).contains(&limits.tool_turns)
        {
            return Err(StoreError::Invalid);
        }
        let [monthly, user, chat] = amounts.map(|v| I64((v * USD).floor() as i64));
        if Sql::execute_write(
            &self.db,
            "agent_save_limits",
            "UPDATE ps_agent_limits SET monthly={}, per_user={}, per_conversation={}, tool_turns={} WHERE id=1",
            vec![monthly, user, chat, I64(limits.tool_turns.into())],
        )
        .await?
            != 1
        {
            return Err(StoreError::Unavailable);
        }
        Ok(limits)
    }

    pub async fn reserve(
        &self,
        user: &str,
        id: Option<&str>,
        engine: &Engine,
        input_bound: i64,
        max_output: i64,
    ) -> Result<Reservation> {
        self.reserve_at(user, id, engine, input_bound, max_output, Utc::now)
            .await
    }

    pub(crate) async fn reserve_at(
        &self,
        user: &str,
        id: Option<&str>,
        engine: &Engine,
        input_bound: i64,
        max_output: i64,
        clock: fn() -> chrono::DateTime<Utc>,
    ) -> Result<Reservation> {
        let prices = engine.prices()?;
        let input_rate = prices[0].max(prices[1]).max(prices[2]);
        let cost = Usage {
            input: input_bound,
            output: max_output,
            ..Usage::default()
        }
        .cost([input_rate, 0, 0, prices[3]])?;
        let (user, chat, engine) = (user.to_owned(), id.map(str::to_owned), engine.clone());
        Sql::run_in_transaction(&self.db, "agent_reserve", move |tx| {
            let (user, chat, engine) = (user.clone(), chat.clone(), engine.clone());
            Box::pin(async move {
                let limits = lock_limits(tx).await?;
                let month = clock().format("%Y-%m").to_string();
                let Some(current) = Sql::fetch_optional(
                    SqlExec::Tx(tx),
                    &format!("SELECT {ENGINE_FIELDS} FROM ps_agent_engines WHERE id={{}}"),
                    &[Text(engine.id.clone())],
                )
                .await?
                else {
                    return Ok(Err(StoreError::Missing));
                };
                if Engine::decode(&current)? != engine || (chat.is_some() && !engine.enabled) {
                    return Ok(Err(StoreError::Invalid));
                }
                let exceeds = |used: i64, limit: i64| used.checked_add(cost).is_none_or(|n| n > limit);
                let totals = Sql::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT CAST(COALESCE(SUM(cost),0) AS BIGINT) AS spent,
                     COALESCE((SELECT cost FROM ps_agent_user_cost WHERE user_id={} AND month={}),0) AS personal
                     FROM ps_agent_usage WHERE month={}",
                    &[Text(user.clone()), Text(month.clone()), Text(month.clone())],
                )
                .await?
                .ok_or_else(|| AppError::Repository("Missing usage aggregate".into()))?;
                if exceeds(totals.i64("spent")?, limits.i64("monthly")?) || exceeds(totals.i64("personal")?, limits.i64("per_user")?) {
                    return Ok(Err(StoreError::Budget));
                }
                if let Some(id) = chat.as_ref() {
                    if tx
                        .execute(
                            "UPDATE ps_agent_conversations SET cost=cost+{}
                        WHERE id={} AND user_id={} AND state='RUNNING' AND cost<={}",
                            &[I64(cost), Text(id.clone()), Text(user.clone()), I64(limits.i64("per_conversation")? - cost)],
                        )
                        .await?
                        != 1
                    {
                        return Ok(Err(StoreError::Budget));
                    }
                }
                tx.execute(
                    "INSERT INTO ps_agent_user_cost (user_id,month,cost) VALUES ({},{},{})
                    ON CONFLICT(user_id) DO UPDATE SET month=excluded.month,
                    cost=CASE WHEN ps_agent_user_cost.month=excluded.month
                         THEN ps_agent_user_cost.cost+excluded.cost ELSE excluded.cost END",
                    &[Text(user.clone()), Text(month.clone()), I64(cost)],
                )
                .await?;
                tx.execute(
                    "INSERT INTO ps_agent_usage (month,engine_id,input_tokens,cache_read,cache_write,output_tokens,unknown_calls,cost)
                    VALUES ({},{},{},0,0,{},1,{})
                    ON CONFLICT(month,engine_id) DO UPDATE SET
                    input_tokens=ps_agent_usage.input_tokens+excluded.input_tokens,
                    output_tokens=ps_agent_usage.output_tokens+excluded.output_tokens,
                    unknown_calls=ps_agent_usage.unknown_calls+1, cost=ps_agent_usage.cost+excluded.cost",
                    &[Text(month.clone()), Text(engine.id.clone()), I64(input_bound), I64(max_output), I64(cost)],
                )
                .await?;
                Ok(Ok(Reservation {
                    user,
                    conversation: chat,
                    month,
                    engine_id: engine.id,
                    prices,
                    cost,
                    input: input_bound,
                    output: max_output,
                }))
            })
        })
        .await?
    }

    pub async fn settle(&self, reservation: Reservation, usage: Usage) -> Result<Option<f64>> {
        let measured = usage.cost(reservation.prices)?;
        let actual = if usage.known {
            measured
        } else {
            reservation.cost.max(measured)
        };
        let delta = actual - reservation.cost;
        Sql::run_in_transaction(&self.db, "agent_settle", move |tx| {
            let (month, user, chat) = (reservation.month.clone(), reservation.user.clone(), reservation.conversation.clone());
            let args = vec![
                I64(usage.input - reservation.input),
                I64(usage.cache_read),
                I64(usage.cache_write),
                I64(usage.output - reservation.output),
                I64(usage.known.into()),
                I64(delta),
                Text(month.clone()),
                Text(reservation.engine_id.clone()),
            ];
            Box::pin(async move {
                lock_limits(tx).await?;
                if tx
                    .execute(
                        "UPDATE ps_agent_usage SET input_tokens=input_tokens+{}, cache_read=cache_read+{},
                    cache_write=cache_write+{},output_tokens=output_tokens+{},unknown_calls=unknown_calls-{},cost=cost+{}
                    WHERE month={} AND engine_id={}",
                        &args,
                    )
                    .await?
                    != 1
                {
                    return Err(AppError::Repository("Missing usage reservation".into()));
                }
                if delta != 0 {
                    // A request started in the previous month cannot refund a new month's budget.
                    tx.execute(
                        "UPDATE ps_agent_user_cost SET cost=cost+{} WHERE user_id={} AND month={}",
                        &[I64(delta), Text(user.clone()), Text(month)],
                    )
                    .await?;
                    if let Some(id) = chat {
                        tx.execute(
                            "UPDATE ps_agent_conversations SET cost=cost+{} WHERE id={} AND user_id={}",
                            &[I64(delta), Text(id), Text(user)],
                        )
                        .await?;
                    }
                }
                Ok(())
            })
        })
        .await?;
        Ok(usage.known.then_some(actual as f64 / USD))
    }

    pub async fn usage(&self, month: &str) -> Result<Vec<MonthlyUsage>> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            "SELECT engine_id,input_tokens,cache_read,cache_write,output_tokens,unknown_calls,cost
             FROM ps_agent_usage WHERE month={} ORDER BY engine_id LIMIT 64",
            &[Text(month.into())],
        )
        .await?;
        rows.into_iter()
            .map(|row| {
                let known = row.i64("unknown_calls")? == 0;
                Ok(MonthlyUsage {
                    engine_id: row.text("engine_id")?,
                    month: month.into(),
                    usage: Usage {
                        input: row.i64("input_tokens")?,
                        cache_read: row.i64("cache_read")?,
                        cache_write: row.i64("cache_write")?,
                        output: row.i64("output_tokens")?,
                        known,
                    },
                    cost_usd: known.then_some(row.i64("cost")? as f64 / USD),
                })
            })
            .collect()
    }
}
