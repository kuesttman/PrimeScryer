use super::{
    Active, Agent, PanelCaller, Reason, Result, Run, db, policy, prompt, refusal, service, stored,
    valid,
};
use scryer_agent::{ErrorKind, Message, Request, Stop, Turn};
use scryer_interface::agent::AgentMessageInput;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const MAX_OUTPUT: u32 = 4096;

pub(super) struct Engines {
    current: String,
    fallback: Option<String>,
}

impl Engines {
    fn switch(&mut self) -> bool {
        let Some(next) = self.fallback.take() else {
            return false;
        };
        self.current = next;
        true
    }

    pub(super) fn before_dispatch(&mut self) {
        // Even a timed-out operation may have committed.
        self.fallback = None;
    }
}

fn select_engines(engines: &[db::Engine]) -> Result<Engines> {
    let primary = engines
        .iter()
        .filter(|e| e.enabled)
        .min_by_key(|e| (!e.is_default, e.fallback))
        .ok_or(refusal::DISABLED)?;
    let backup = engines
        .iter()
        .find(|e| e.enabled && e.fallback && e.id != primary.id);
    Ok(Engines {
        current: primary.id.clone(),
        fallback: backup.map(|e| e.id.clone()),
    })
}

fn user_payload(input: &AgentMessageInput) -> Result<String> {
    if input.text.trim().is_empty()
        || input.text.len() > 16384
        || input.route.as_deref().is_some_and(|s| {
            s.len() > 512
                || !s.starts_with('/')
                || s.starts_with("//")
                || s.contains(['?', '#'])
                || s.chars().any(char::is_control)
        })
        || input.title_id.as_ref().is_some_and(|s| s.0.len() > 128)
        || input
            .conversation_id
            .as_ref()
            .is_some_and(|s| s.0.len() > 128)
    {
        return Err(refusal::INVALID);
    }
    let content = if input.route.is_none() && input.title_id.is_none() {
        input.text.clone()
    } else {
        serde_json::json!({"message":input.text,"screen":{"route":input.route,"titleId":input.title_id}}).to_string()
    };
    serde_json::to_string(&[Message::User(content)]).map_err(|_| refusal::INVALID)
}

impl Agent {
    pub(super) async fn start(
        self: Arc<Self>,
        panel: PanelCaller,
        input: AgentMessageInput,
    ) -> Result<String> {
        let payload = user_payload(&input)?;
        let user_slot = self.registry.user_slot(&panel.caller.user().id)?;
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| refusal::BUSY)?;
        let engines = select_engines(&self.store.engines().await.map_err(stored)?)?;
        let coordinator = panel.auth.app.restore_coordinator().clone();
        let admission = coordinator
            .admit_request()
            .await
            .map_err(|_| refusal::UNAVAILABLE)?;
        let (started, rx) = oneshot::channel();
        // Keep the durable claim and its finalizer together even if GraphQL times out.
        coordinator.spawn_task(async move {
            let _slots = (slot, user_slot);
            let user = panel.caller.user().id.clone();
            if started.is_closed() || !valid(&panel) {
                return;
            }
            let id = match self
                .store
                .start(
                    &user,
                    input.conversation_id.as_ref().map(|i| i.0.as_str()),
                    &input.text,
                    &payload,
                )
                .await
            {
                Ok(id) => id,
                Err(e) => {
                    let _ = started.send(Err(stored(e)));
                    return;
                }
            };
            let cancel = CancellationToken::new();
            let feed = self.registry.feed(&user);
            self.registry.active().insert(
                id.clone(),
                Active {
                    user,
                    cancel: cancel.clone(),
                    pending: None,
                },
            );
            let run = Run {
                agent: self,
                panel,
                id,
                feed,
                cancel,
            };
            if started.send(Ok(run.id.clone())).is_err() {
                run.cancel.cancel()
            }
            run.drive(engines).await;
        });
        // Registration is now visible to drain. Never keep request admission
        // across a model response or an operator decision.
        drop(admission);
        rx.await.map_err(|_| refusal::SESSION)?
    }
}

pub(super) async fn restore_started(owner: &scryer_application::RestoreCoordinator) {
    loop {
        let changed = owner.changed.notified();
        if owner.blocks_application() {
            return;
        }
        tokio::select! {
            () = owner.shutdown_workers.cancelled() => return,
            () = changed => {}
        }
    }
}

async fn expired(exp: Option<i64>) {
    let Some(exp) = exp else {
        return std::future::pending().await;
    };
    let remaining = exp
        .saturating_mul(1000)
        .saturating_sub(chrono::Utc::now().timestamp_millis());
    tokio::time::sleep(Duration::from_millis(remaining.max(0) as u64)).await;
}

impl Run {
    async fn drive(self, engines: Engines) {
        let mut retry = None;
        let mut epoch = self.panel.auth.auth_runtime.subscribe_epoch();
        let result = tokio::select! {
            biased;
            ()=restore_started(self.panel.auth.app.restore_coordinator())=>Err(refusal::STOPPED),
            ()=expired(self.panel.expires_at)=>Err(refusal::SESSION),
            ()=self.panel.revocation.clone().until_revoked()=>Err(refusal::SESSION),
            _=epoch.wait_for(|epoch|*epoch!=self.panel.epoch)=>Err(refusal::SESSION),
            result=self.converse(engines,&mut retry)=>result,
        };
        // Remove before making the conversation available to another turn.
        self.agent.registry.active().remove(&self.id);
        let mut event = self.event("END");
        let state = match result {
            Ok(()) => "COMPLETED",
            Err(refusal::STOPPED) => "STOPPED",
            Err(refusal::SESSION) => "INTERRUPTED",
            Err(_) => "FAILED",
        };
        if self
            .agent
            .store
            .finish(self.user(), &self.id, state)
            .await
            .is_err()
        {
            event.reason = Some(refusal::UNAVAILABLE.into());
            event.state = Some("INTERRUPTED".into());
        } else {
            event.state = Some(state.into());
            event.reason = result.err().map(String::from);
            event.retry_after_seconds = retry;
        }
        self.emit(event);
    }

    async fn converse(&self, mut engines: Engines, retry: &mut Option<i32>) -> Result<()> {
        let store = &self.agent.store;
        let rows = store.history(self.user(), &self.id).await.map_err(stored)?;
        let (mut history, mut bytes) = tokio::task::spawn_blocking(move || {
            let mut history = Vec::new();
            let mut bytes = 0;
            for row in rows {
                bytes += row.len();
                history.extend(
                    serde_json::from_str::<Vec<Message>>(&row).map_err(|_| refusal::INVALID)?,
                );
            }
            Ok::<_, Reason>((history, bytes))
        })
        .await
        .map_err(|_| refusal::UNAVAILABLE)??;
        let mut rounds = 0;
        let mut pauses = 0;
        let limit = store.limits().await.map_err(stored)?.tool_turns;
        loop {
            self.live().await?;
            let turn = match self.generate(&engines.current, &history, bytes).await? {
                Ok(turn) => turn,
                Err(e) => {
                    if engines.switch() {
                        self.emit(self.event("RESET"));
                        continue;
                    }
                    *retry = e
                        .retry_after
                        .map(|d| d.as_secs().min(i32::MAX as u64) as i32);
                    return Err(service::provider_reason(e.kind));
                }
            };
            self.live().await?;
            let stop = turn.stop;
            let mut results = Vec::new();
            let outcome = match stop {
                Stop::ToolUse if rounds < limit => {
                    rounds += 1;
                    for call in &turn.calls {
                        results.push(self.invoke(call, &mut engines).await?);
                    }
                    None
                }
                Stop::ToolUse => return Err(refusal::TURN_LIMIT),
                Stop::PauseTurn if pauses < limit => {
                    pauses += 1;
                    None
                }
                Stop::PauseTurn => Some(Err(refusal::TURN_LIMIT)),
                Stop::End => Some(Ok(())),
                Stop::MaxTokens => Some(Err(refusal::MAX_TOKENS)),
                Stop::Refusal => Some(Err(refusal::REFUSAL)),
                Stop::Unknown => Some(Err(refusal::UNKNOWN_STOP)),
                Stop::SchemaEnforcementFailed => {
                    self.emit(self.event("RESET"));
                    return Err(refusal::SCHEMA_FAILED);
                }
            };
            // Commit a complete assistant + tool-result group as one unit. A stopped
            // group is never replayed, even if the preceding tool already committed.
            let text = turn.text.clone();
            let mut group = vec![Message::Assistant(turn)];
            if !results.is_empty() {
                group.push(Message::Results(results))
            }
            let (group, payload) = tokio::task::spawn_blocking(move || {
                let payload = serde_json::to_string(&group).map_err(|_| refusal::INVALID)?;
                Ok::<_, Reason>((group, payload))
            })
            .await
            .map_err(|_| refusal::UNAVAILABLE)??;
            store
                .append(self.user(), &self.id, "assistant", &text, &payload)
                .await
                .map_err(stored)?;
            bytes += payload.len();
            history.extend(group);
            if let Some(outcome) = outcome {
                return outcome;
            }
        }
    }

    async fn generate(
        &self,
        id: &str,
        history: &[Message],
        bytes: usize,
    ) -> Result<std::result::Result<Turn, scryer_agent::Error>> {
        let store = &self.agent.store;
        let (settings, key) = store.credentials(id).await.map_err(stored)?;
        if !settings.enabled {
            return Err(refusal::DISABLED);
        }
        let provider = service::provider(&settings, key)?;
        let request = Request {
            system: prompt::SYSTEM,
            tools: &policy::TOOLS,
            history,
            max_tokens: MAX_OUTPUT,
        };
        // Reserve one token per serialized byte plus framing and the entire possible
        // completion. Settlement replaces this upper estimate with reported usage.
        let prefix = serde_json::to_vec(request.tools)
            .map_err(|_| refusal::INVALID)?
            .len()
            + request.system.len();
        let bound = (bytes + prefix + 1024 + history.len() * 64) as i64;
        self.live().await?;
        let reservation = store
            .reserve(
                self.user(),
                Some(&self.id),
                &settings,
                bound,
                MAX_OUTPUT.into(),
            )
            .await
            .map_err(stored)?;
        let month = reservation.month.clone();
        let emitted = AtomicUsize::new(0);
        let delta = |text: &str| {
            emitted.fetch_add(text.len(), Ordering::Relaxed);
            let mut event = self.event("TEXT");
            event.text = Some(text.into());
            self.emit(event);
        };
        let response = tokio::select! {
            biased;
            ()=self.cancel.cancelled()=>None,
            result=tokio::time::timeout(Duration::from_secs(180),provider.stream(request,&delta))=>
                Some(result.unwrap_or_else(|_|Err(ErrorKind::Unavailable.into()))),
        };
        let usage = match &response {
            Some(Ok(turn)) if turn.usage.is_some() => measured(turn.usage.unwrap())?,
            Some(Err(e)) if e.unbilled_rejection() => db::Usage {
                known: true,
                ..Default::default()
            },
            _ => {
                // Compatible providers may omit counters. Publish estimates but never
                // turn an absent cost into a zero-dollar invoice.
                let output = response
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .and_then(|t| serde_json::to_vec(&t.calls).ok())
                    .map_or(0, |v| v.len());
                db::Usage {
                    input: bound.div_euclid(4),
                    output: (emitted.load(Ordering::Relaxed) + output).div_ceil(4) as i64,
                    ..Default::default()
                }
            }
        };
        let cost_usd = store.settle(reservation, usage).await.map_err(stored)?;
        let mut event = self.event("USAGE");
        if cost_usd.is_none() {
            event.reason = Some(refusal::UNKNOWN_COST.into())
        }
        event.usage = Some(service::usage(db::MonthlyUsage {
            engine_id: id.to_owned(),
            month,
            usage,
            cost_usd,
        }));
        self.emit(event);
        response.ok_or(refusal::STOPPED)
    }
}

fn measured(u: scryer_agent::Usage) -> Result<db::Usage> {
    let count = |n: u64| i64::try_from(n).map_err(|_| refusal::ENGINE_INVALID_RESPONSE);
    Ok(db::Usage {
        known: true,
        input: count(u.input)?,
        output: count(u.output)?,
        cache_read: count(u.cache_read)?,
        cache_write: count(u.cache_write)?,
    })
}

#[test]
fn agent_fallback_is_single_use_and_ends_before_dispatch() {
    let primary = db::Engine {
        id: "primary".into(),
        name: "primary".into(),
        model: "fixture".into(),
        kind: "ANTHROPIC".into(),
        endpoint: None,
        key_set: true,
        enabled: true,
        is_default: true,
        fallback: false,
        input_price: 1.,
        cache_read_price: 1.,
        cache_write_price: 1.,
        output_price: 1.,
    };
    let other = db::Engine {
        id: "other".into(),
        fallback: true,
        is_default: false,
        ..primary.clone()
    };
    let mut choices = [other, primary];
    let mut before = select_engines(&choices).unwrap();
    assert_eq!(before.current, "primary");
    assert!(before.switch());
    assert_eq!(before.current, "other");
    assert!(!before.switch());
    let mut after = select_engines(&choices).unwrap();
    after.before_dispatch();
    assert!(!after.switch());
    assert_eq!(after.current, "primary");
    choices[0].enabled = false;
    assert!(!select_engines(&choices).unwrap().switch());
    choices[1].enabled = false;
    assert!(matches!(select_engines(&choices), Err(refusal::DISABLED)));
}
