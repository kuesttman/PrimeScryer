use super::*;

#[derive(Clone, Debug)]
pub struct Conversation {
    pub id: String,
    pub state: String,
    pub updated_at: String,
    pub cost_usd: f64,
}

#[derive(Clone, Debug)]
pub struct Message {
    pub role: String,
    pub text: String,
    pub created_at: String,
}

#[derive(Clone, Debug)]
pub struct Action {
    pub id: String,
    pub operation: String,
    pub state: String,
    pub created_at: String,
    pub origin: String,
    pub user_id: String,
    pub conversation_id: String,
}

fn page(user: &str, id: &str, offset: i64, limit: i64) -> [SqlArg; 4] {
    [
        Text(id.into()),
        Text(user.into()),
        I64(limit.clamp(1, 100)),
        I64(offset.max(0)),
    ]
}

impl AgentStore {
    /// Single-node startup, before accepting requests. Never replay tools.
    pub async fn recover(&self) -> Result<()> {
        let pending = Sql::fetch_optional(
            self.db.read_exec(),
            "SELECT admins_migrated FROM ps_agent_limits WHERE id=1 AND
             (admins_migrated=0 OR EXISTS(SELECT 1 FROM ps_agent_conversations WHERE state='RUNNING')
                OR EXISTS(SELECT 1 FROM ps_agent_actions WHERE state='RUNNING'))",
            &[],
        )
        .await?;
        if pending.is_none() {
            return Ok(());
        }
        Sql::run_in_transaction(&self.db, "agent_recover", |tx| {
            Box::pin(async move {
                // Existing full admins keep their status. A later explicit
                // revocation must survive every subsequent restart.
                if tx.execute("UPDATE ps_agent_limits SET admins_migrated=1 WHERE id=1 AND admins_migrated=0", &[]).await? == 1 {
                    tx.execute(
                        "UPDATE user_app_permission_masks SET permission_mask=permission_mask | 32, updated_at={}
                            WHERE (permission_mask & 31)=31 AND (permission_mask & 32)=0",
                        &[SqlArg::Timestamp(Utc::now())],
                    )
                    .await?;
                }
                tx.execute("UPDATE ps_agent_actions SET state='INTERRUPTED' WHERE state='RUNNING'", &[]).await?;
                let at = tx.timestamp_text_arg(&now())?;
                tx.execute("UPDATE ps_agent_conversations SET state='INTERRUPTED',updated_at={} WHERE state='RUNNING'", &[at])
                    .await?;
                Ok(())
            })
        })
        .await?;
        Ok(())
    }

    pub async fn start(
        &self,
        user: &str,
        id: Option<&str>,
        text: &str,
        payload: &str,
    ) -> Result<String> {
        self.write_message(user, id, "user", text, payload, true)
            .await
    }

    pub async fn append(
        &self,
        user: &str,
        id: &str,
        role: &str,
        text: &str,
        payload: &str,
    ) -> Result<()> {
        self.write_message(user, Some(id), role, text, payload, false)
            .await
            .map(|_| ())
    }

    async fn write_message(
        &self,
        user: &str,
        id: Option<&str>,
        role: &str,
        text: &str,
        payload: &str,
        start: bool,
    ) -> Result<String> {
        let create = id.is_none();
        let id = id.map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
        if payload.len() > 1_048_576 || text.len() > 1_048_576 {
            return Err(StoreError::Invalid);
        }
        let size = payload.len() as i64;
        let args = [Text(role.into()), Text(text.into()), Text(payload.into())];
        let user = user.to_owned();
        Sql::run_in_transaction(&self.db, "agent_message", move |tx| {
            let (id, user, fields) = (id.clone(), user.clone(), args.clone());
            Box::pin(async move {
                let at = tx.timestamp_text_arg(&now())?;
                if create {
                    tx.execute(
                        "INSERT INTO ps_agent_conversations (id,user_id,state,updated_at,message_count,payload_bytes)
                        VALUES ({},{},'RUNNING',{},1,{})",
                        &[Text(id.clone()), Text(user.clone()), at.clone(), I64(size)],
                    )
                    .await?;
                } else {
                    // The owner, idle/running check, sequence allocation and
                    // context budget form one conditional write, even on PG.
                    // A new operator message needs a slot for the reply.
                    let predicate = if start {
                        "state<>'RUNNING' AND message_count<255"
                    } else {
                        "state='RUNNING' AND message_count<256"
                    };
                    let statement = format!(
                        "UPDATE ps_agent_conversations SET state='RUNNING', updated_at={{}},
                        message_count=message_count+1,payload_bytes=payload_bytes+{{}}
                        WHERE id={{}} AND user_id={{}} AND {predicate}
                        AND payload_bytes<={{}}"
                    );
                    if tx
                        .execute(&statement, &[at.clone(), I64(size), Text(id.clone()), Text(user.clone()), I64(1_048_576 - size)])
                        .await?
                        != 1
                    {
                        let row = Sql::fetch_optional(
                            SqlExec::Tx(tx),
                            "SELECT state FROM ps_agent_conversations WHERE id={} AND user_id={}",
                            &[Text(id.clone()), Text(user.clone())],
                        )
                        .await?;
                        return Ok(Err(match row {
                            None => StoreError::Missing,
                            Some(r) if (r.text("state")? == "RUNNING") == start => StoreError::Busy,
                            _ => StoreError::Invalid,
                        }));
                    }
                }
                let [role, body, payload] = fields;
                tx.execute(
                    "INSERT INTO ps_agent_messages (conversation_id,seq,role,body,payload,created_at)
                    SELECT id,message_count,{},{},{},{} FROM ps_agent_conversations WHERE id={} AND user_id={}",
                    &[role, body, payload, at, Text(id.clone()), Text(user)],
                )
                .await?;
                Ok(Ok(id))
            })
        })
        .await?
    }

    pub async fn finish(&self, user: &str, id: &str, state: &str) -> Result<()> {
        if state == "RUNNING" {
            return Err(StoreError::Invalid);
        }
        let (user, id, state) = (user.to_owned(), id.to_owned(), state.to_owned());
        Sql::run_in_transaction(&self.db, "agent_finish", move |tx| {
            let (user, id, state) = (user.clone(), id.clone(), state.clone());
            Box::pin(async move {
                let at = tx.timestamp_text_arg(&now())?;
                if tx
                    .execute(
                        "UPDATE ps_agent_conversations SET state={},updated_at={} WHERE id={} AND user_id={} AND state='RUNNING'",
                        &[Text(state), at, Text(id.clone()), Text(user)],
                    )
                    .await?
                    != 1
                {
                    return Ok(Err(StoreError::Missing));
                }
                if Sql::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT 1 FROM ps_agent_actions WHERE conversation_id={} AND state='RUNNING' LIMIT 1",
                    &[Text(id.clone())],
                )
                .await?
                .is_some()
                {
                    tx.execute("UPDATE ps_agent_actions SET state='INTERRUPTED' WHERE conversation_id={} AND state='RUNNING'", &[Text(id)])
                        .await?;
                }
                Ok(Ok(()))
            })
        })
        .await?
    }

    pub async fn conversations(
        &self,
        user: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Conversation>> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            "SELECT id,state,updated_at,cost FROM ps_agent_conversations WHERE user_id={} ORDER BY updated_at DESC,id LIMIT {} OFFSET {}",
            &[Text(user.into()), I64(limit.clamp(1, 100)), I64(offset.max(0))],
        )
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(Conversation {
                    id: row.text("id")?,
                    state: row.text("state")?,
                    updated_at: row.timestamp_text("updated_at")?,
                    cost_usd: row.i64("cost")? as f64 / (PRICE_SCALE * PRICE_SCALE),
                })
            })
            .collect()
    }

    pub async fn history(&self, user: &str, id: &str) -> Result<Vec<String>> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            "SELECT m.payload FROM ps_agent_messages m JOIN ps_agent_conversations c ON c.id=m.conversation_id
             WHERE m.conversation_id={} AND c.user_id={} ORDER BY m.seq LIMIT 257",
            &[Text(id.into()), Text(user.into())],
        )
        .await?;
        if rows.is_empty() {
            return Err(StoreError::Missing);
        }
        let payloads = rows
            .iter()
            .map(|r| r.text("payload"))
            .collect::<AppResult<Vec<_>>>()?;
        if payloads.len() > 256 || payloads.iter().map(String::len).sum::<usize>() > 1_048_576 {
            return Err(StoreError::Invalid);
        }
        Ok(payloads)
    }

    pub async fn messages(
        &self,
        user: &str,
        id: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Message>> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            "SELECT m.role,m.body,m.created_at FROM ps_agent_messages m JOIN ps_agent_conversations c ON c.id=m.conversation_id
             WHERE m.conversation_id={} AND c.user_id={} ORDER BY m.seq DESC LIMIT {} OFFSET {}",
            &page(user, id, offset, limit),
        )
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(Message {
                    role: row.text("role")?,
                    text: row.text("body")?,
                    created_at: row.timestamp_text("created_at")?,
                })
            })
            .collect()
    }

    pub async fn actions(
        &self,
        user: &str,
        id: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Action>> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            "SELECT a.id,a.operation,a.state,a.created_at FROM ps_agent_actions a JOIN ps_agent_conversations c ON c.id=a.conversation_id
             WHERE a.conversation_id={} AND c.user_id={} ORDER BY a.created_at DESC,a.id DESC LIMIT {} OFFSET {}",
            &page(user, id, offset, limit),
        )
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(Action {
                    id: row.text("id")?,
                    operation: row.text("operation")?,
                    state: row.text("state")?,
                    created_at: row.timestamp_text("created_at")?,
                    origin: "agent".into(),
                    user_id: user.into(),
                    conversation_id: id.into(),
                })
            })
            .collect()
    }

    /// Record the intent before dispatch, keeping all arguments and results
    /// out of the general history. A crash leaves a visible interrupted action.
    pub async fn begin_action(&self, user: &str, id: &str, operation: &str) -> Result<String> {
        let (user, id, operation) = (user.to_owned(), id.to_owned(), operation.to_owned());
        Sql::run_in_transaction(&self.db, "agent_begin_action", move |tx| {
            let (user, id, operation) = (user.clone(), id.clone(), operation.clone());
            Box::pin(async move {
                let at = tx.timestamp_text_arg(&now())?;
                let action = Uuid::new_v4().to_string();
                if tx
                    .execute(
                        "INSERT INTO ps_agent_actions (id,conversation_id,operation,state,created_at)
                    SELECT {},id,{},'RUNNING',{} FROM ps_agent_conversations WHERE id={} AND user_id={} AND state='RUNNING'",
                        &[Text(action.clone()), Text(operation.clone()), at.clone(), Text(id.clone()), Text(user.clone())],
                    )
                    .await?
                    != 1
                {
                    return Ok(Err(StoreError::Missing));
                }
                tx.execute(
                    "INSERT INTO history_events (id,event_type,actor_user_id,message,occurred_at,created_at,source,metadata_json)
                    VALUES ({},'action_triggered',{},{},{},{},'agent',{})",
                    &[
                        Text(action.clone()),
                        Text(user),
                        Text(operation),
                        at.clone(),
                        at,
                        SqlArg::Json(serde_json::json!({"conversationId":id})),
                    ],
                )
                .await?;
                Ok(Ok(action))
            })
        })
        .await?
    }

    pub async fn end_action(&self, user: &str, id: &str, action: &str, state: &str) -> Result<()> {
        if state == "RUNNING" {
            return Err(StoreError::Invalid);
        }
        let count = Sql::execute_write(
            &self.db,
            "agent_end_action",
            "UPDATE ps_agent_actions SET state={} WHERE id={} AND conversation_id={} AND state='RUNNING'
            AND EXISTS (SELECT 1 FROM ps_agent_conversations c WHERE c.id=ps_agent_actions.conversation_id AND c.user_id={})",
            vec![Text(state.into()), Text(action.into()), Text(id.into()), Text(user.into())],
        )
        .await?;
        if count != 1 {
            return Err(StoreError::Missing);
        }
        Ok(())
    }
}
