//! Leaving dialogs, against a fake account. No scenario reaches Telegram.
use super::*;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Mutex;

const OPERATOR: &str = "operator";

#[derive(Clone)]
enum Standing {
    In(&'static str),
    Owned(&'static str),
    Migrated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Call {
    List,
    Ask(i64),
    Leave(i64),
}

enum Reply {
    Fail(Failure),
    Pass,
    /// Carried out, but the answer never arrived.
    Lost,
    /// Carried out once the test resumes it.
    Wait,
    /// The same, with a lost answer.
    WaitLost,
    /// Block until the batch is cancelled.
    Hold,
}

#[derive(Default)]
struct World {
    dialogs: Mutex<BTreeMap<i64, Standing>>,
    peers: Mutex<HashSet<i64>>,
    replies: Mutex<Vec<(Call, Reply)>>,
    calls: Mutex<Vec<Call>>,
    held: Notify,
    resume: Notify,
    truncated: AtomicBool,
}

impl World {
    fn reply(&self, call: Call) -> Option<Reply> {
        self.calls.lock().unwrap().push(call);
        let mut replies = self.replies.lock().unwrap();
        let at = replies.iter().position(|(expected, _)| *expected == call)?;
        Some(replies.remove(at).1)
    }

    fn on(&self, call: Call, replies: impl IntoIterator<Item = Reply>) {
        let replies = replies.into_iter().map(|reply| (call, reply));
        self.replies.lock().unwrap().extend(replies);
    }

    fn take_calls(&self) -> Vec<Call> {
        assert!(self.replies.lock().unwrap().is_empty(), "unused replies");
        std::mem::take(&mut self.calls.lock().unwrap())
    }
}

/// Stands still during the login and jumps to each deadline afterwards.
struct Jump {
    now: watch::Sender<DateTime<Utc>>,
    waits: Mutex<VecDeque<i64>>,
    running: AtomicBool,
}

#[async_trait]
impl TelegramClock for Jump {
    fn now(&self) -> DateTime<Utc> {
        *self.now.borrow()
    }

    async fn until(&self, end: DateTime<Utc>) {
        if !self.running.load(Ordering::SeqCst) {
            return std::future::pending().await;
        }
        let wait = (end - self.now()).num_seconds();
        self.waits.lock().unwrap().push_back(wait);
        self.now.send_modify(|now| *now = end.max(*now));
    }
}

struct Account(Arc<World>);

impl Gateway for Account {
    fn forget_dialogs(&self) {
        self.0.peers.lock().unwrap().clear();
    }

    fn open(
        &self,
        _: i64,
        _: Option<i64>,
        _: i32,
        _: SecretText,
        _: Option<SecretText>,
    ) -> Remote<Box<dyn Client>> {
        Ok(Box::new(Member(self.0.clone())))
    }
}

struct Member(Arc<World>);

#[async_trait]
impl Client for Member {
    async fn login(&mut self, _: Step, _: &CancellationToken) -> Remote<Challenge> {
        Ok(Challenge::Authorized(17))
    }

    fn session(&mut self) -> Remote<SecretText> {
        Ok(SecretText::new("fixture-session"))
    }

    async fn close(&mut self) -> Remote<()> {
        Ok(())
    }

    async fn public_name(&mut self, _: &CancellationToken) -> Remote<Option<String>> {
        Ok(None)
    }

    fn resume_history(&mut self) {
        unreachable!("a departure never resumes a history walk")
    }

    fn has_peer(&self, id: i64) -> bool {
        self.0.peers.lock().unwrap().contains(&id)
    }

    fn invalidate_peer(&mut self, id: i64) {
        self.0.peers.lock().unwrap().remove(&id);
    }

    async fn page(&mut self, _: &CancellationToken) -> Remote<Page> {
        if let Some(Reply::Fail(failure)) = self.0.reply(Call::List) {
            return Err(failure);
        }
        let channels: Vec<_> = self
            .0
            .dialogs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, standing)| match standing {
                Standing::In(name) | Standing::Owned(name) => Some(Peer {
                    id: *id,
                    name: (*name).into(),
                    username: None,
                    description: None,
                    kind: suggest::ChannelKind::Group,
                    restricted: false,
                    archived: false,
                    last_message_at: None,
                }),
                Standing::Migrated => None,
            })
            .collect();
        let mut peers = self.0.peers.lock().unwrap();
        peers.extend(channels.iter().map(|peer| peer.id));
        Ok(Page {
            channels,
            more: false,
            truncated: self.0.truncated.load(Ordering::SeqCst),
        })
    }

    async fn counts(&mut self, _: i64, _: &CancellationToken) -> Remote<Counts> {
        Ok(Counts {
            videos: 0,
            documents: 0,
            inexact: false,
        })
    }

    async fn sample(&mut self, _: i64, _: &CancellationToken) -> Remote<Vec<suggest::Sample>> {
        Ok(vec![])
    }

    async fn history(
        &mut self,
        _: i64,
        _: HistoryRequest,
        _: &CancellationToken,
    ) -> Remote<HistoryPage> {
        unreachable!("a departure never reads messages")
    }

    async fn membership(&mut self, id: i64, cancel: &CancellationToken) -> Remote<Membership> {
        assert!(self.has_peer(id));
        if cancel.is_cancelled() {
            return Err(Failure::new(refusal::CANCELLED));
        }
        match self.0.reply(Call::Ask(id)) {
            Some(Reply::Fail(failure)) => return Err(failure),
            Some(Reply::Hold) => {
                self.0.held.notify_one();
                cancel.cancelled().await;
                return Err(Failure::new(refusal::CANCELLED));
            }
            Some(Reply::Pass) | None => {}
            Some(_) => unreachable!("asking changes nothing"),
        }
        let member = |name: &str, owned| Membership::Member {
            name: name.into(),
            owned,
        };
        Ok(match self.0.dialogs.lock().unwrap().get(&id) {
            Some(Standing::In(name)) => member(name, false),
            Some(Standing::Owned(name)) => member(name, true),
            Some(Standing::Migrated) => Membership::Migrated,
            None => Membership::Gone,
        })
    }

    async fn leave(&mut self, id: i64) -> Remote<()> {
        assert!(self.has_peer(id));
        let reply = self.0.reply(Call::Leave(id));
        if let Some(Reply::Fail(failure)) = reply {
            return Err(failure);
        }
        if let Some(Reply::Wait | Reply::WaitLost) = reply {
            self.0.held.notify_one();
            self.0.resume.notified().await;
        }
        self.0.dialogs.lock().unwrap().remove(&id);
        match reply {
            Some(Reply::Lost | Reply::WaitLost) => Err(Failure::new(refusal::TIMEOUT)),
            _ => Ok(()),
        }
    }
}

type Outcome = (i64, LeaveStatus, Option<&'static str>, Option<u32>);

const NAMES: [(i64, &str); 6] = [
    (1, "Alpha"),
    (2, "Beta"),
    (3, "Gamma"),
    (4, "Delta"),
    (5, "Epsilon"),
    (6, "Zeta"),
];

fn request(id: i64) -> LeaveRequest {
    LeaveRequest {
        id,
        name: NAMES.iter().find(|(n, _)| *n == id).unwrap().1.into(),
        source_confirmed: false,
    }
}

fn requests(ids: impl IntoIterator<Item = i64>) -> Vec<LeaveRequest> {
    ids.into_iter().map(request).collect()
}

struct Fixture<'a> {
    h: &'a Harness,
    world: Arc<World>,
    clock: Arc<Jump>,
    app: Arc<TelegramService>,
}

impl Fixture<'_> {
    /// Join all dialogs again and read them as a discovery does.
    async fn rejoin(&self) {
        let joined = NAMES.map(|(id, name)| (id, Standing::In(name))).into();
        *self.world.dialogs.lock().unwrap() = joined;
        self.discover().await;
    }

    async fn discover(&self) {
        let mut progress = self.app.observe();
        self.app.refresh().await.unwrap();
        progress.wait_for(|p| !p.running).await.unwrap();
        assert_eq!(progress.borrow().error, None);
        self.world.take_calls();
        self.clock.waits.lock().unwrap().clear();
    }

    async fn settled(&self) -> Vec<Outcome> {
        let mut batch = self.app.observe_departures();
        let batch = batch.wait_for(|b| !b.running).await.unwrap();
        assert!(batch.started_at.is_some());
        batch
            .items
            .iter()
            .map(|item| (item.id, item.status, item.code, item.wait_seconds))
            .collect()
    }

    async fn leave(&self, requests: Vec<LeaveRequest>) -> Vec<Outcome> {
        self.app.leave(OPERATOR, requests, true).await.unwrap();
        self.settled().await
    }

    async fn refused(&self, requests: Vec<LeaveRequest>, confirmed: bool) -> Option<&'static str> {
        self.app
            .leave(OPERATOR, requests, confirmed)
            .await
            .unwrap_err()
            .validation_reason()
    }

    /// Present and enabled flags by dialog.
    async fn saved(&self, id: i64) -> (bool, bool) {
        let rows = self.app.list(Filter::default()).await.unwrap();
        let row = rows.iter().find(|row| row.id == id).unwrap();
        (row.present, row.enabled)
    }

    async fn audited(&self) -> i64 {
        self.h
            .count(
                "SELECT COUNT(*) AS n FROM domain_events WHERE event_type = 'configuration_changed'
                 AND actor_user_id = 'operator'",
                &[],
            )
            .await
    }
}

fn left(id: i64) -> Outcome {
    (id, LeaveStatus::Left, None, None)
}

fn refused(id: i64, code: &'static str) -> Outcome {
    (id, LeaveStatus::Refused, Some(code), None)
}

fn fail(code: &'static str) -> Reply {
    Reply::Fail(Failure::new(code))
}

fn flood(seconds: u32) -> Reply {
    Reply::Fail(Failure::flood(seconds))
}

/// A connected account that belongs to every dialog.
async fn connected(h: &Harness) -> Fixture<'_> {
    let world = Arc::new(World::default());
    let clock = Arc::new(Jump {
        now: watch::channel("2026-01-01T00:00:00Z".parse().unwrap()).0,
        waits: Default::default(),
        running: AtomicBool::new(false),
    });
    let app = Arc::new(TelegramService::new(
        Arc::new(super::super::Store::new(h.datastore.clone())),
        Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        ))))),
        Arc::new(Account(world.clone())),
        clock.clone(),
    ));
    let f = Fixture {
        h,
        world: world.clone(),
        clock: clock.clone(),
        app: app.clone(),
    };
    app.configure(123, SecretText::new("a".repeat(32)))
        .await
        .unwrap();
    assert_eq!(
        f.refused(requests([1]), true).await,
        Some(refusal::INVALID_STATE)
    );
    app.begin(OPERATOR, None).await.unwrap();
    app.observe()
        .wait_for(|p| !p.running && p.pages == 1)
        .await
        .unwrap();
    clock.running.store(true, Ordering::SeqCst);
    f.rejoin().await;
    f
}

async fn batches(h: &Harness) {
    use Call::{Ask, Leave, List};
    use LeaveStatus::{AlreadyAbsent, Postponed};
    let f = connected(h).await;
    let (world, clock, app) = (&f.world, &f.clock, &f.app);

    // The whole request is refused before anything reaches Telegram.
    assert_eq!(
        f.refused(requests([1]), false).await,
        Some(refusal::LEAVE_UNCONFIRMED)
    );
    let oversized = (1..=101)
        .map(|id| LeaveRequest {
            id,
            name: String::new(),
            source_confirmed: false,
        })
        .collect();
    let mut long_name = request(1);
    long_name.name = "x".repeat(2000);
    for invalid in [vec![], requests([1, 1]), oversized, vec![long_name]] {
        assert_eq!(
            f.refused(invalid, true).await,
            Some(refusal::INVALID_REQUEST)
        );
    }
    assert!(!app.departures().running && app.departures().items.is_empty());
    assert!(world.take_calls().is_empty());

    // A monitored dialog needs its own confirmation. Its files stay.
    app.enable(1, true).await.unwrap();
    app.enable(2, true).await.unwrap();
    h.exec(
        "INSERT INTO ps_telegram_files
         (account_id, channel_id, message_id, media, parsed, parts, status)
         VALUES (17, 1, 9, 'null', 'null', 1, 'COMPLETE')",
        vec![],
    )
    .await;
    let mut confirmed = request(1);
    confirmed.source_confirmed = true;
    let mut unknown = request(3);
    unknown.id = 99;
    assert_eq!(
        f.leave(vec![confirmed, request(2), unknown, request(3)])
            .await,
        [
            left(1),
            refused(2, refusal::LEAVE_SOURCE_UNCONFIRMED),
            refused(99, refusal::CHANNEL_UNKNOWN),
            left(3),
        ]
    );
    assert_eq!(world.take_calls(), [Ask(1), Leave(1), Ask(3), Leave(3)]);
    assert_eq!(
        std::mem::take(&mut *clock.waits.lock().unwrap()),
        [3],
        "departures are paced"
    );
    assert_eq!(f.saved(1).await, (false, false));
    assert_eq!(f.saved(2).await, (true, true));
    assert_eq!(f.audited().await, 2);
    let kept = "SELECT COUNT(*) AS n FROM ps_telegram_files WHERE channel_id = 1";
    assert_eq!(h.count(kept, &[]).await, 1);
    // The next discovery agrees, and a new membership starts disabled.
    f.discover().await;
    assert_eq!(f.saved(1).await, (false, false));
    f.rejoin().await;
    assert_eq!(f.saved(1).await, (true, false));
    assert_eq!(h.count(kept, &[]).await, 1);

    // What the operator saw is checked against Telegram for each dialog.
    world.dialogs.lock().unwrap().extend([
        (1, Standing::Owned("Alpha")),
        (3, Standing::In("Renamed")),
        (4, Standing::Migrated),
    ]);
    world.dialogs.lock().unwrap().remove(&5);
    world.on(Leave(6), [fail(refusal::CHANNEL_ABSENT)]);
    assert_eq!(
        f.leave(requests([1, 3, 4, 5, 6])).await,
        [
            refused(1, refusal::CHANNEL_OWNED),
            refused(3, refusal::CHANNEL_CHANGED),
            refused(4, refusal::CHANNEL_CHANGED),
            (5, AlreadyAbsent, None, None),
            (6, AlreadyAbsent, None, None),
        ]
    );
    assert_eq!(
        world.take_calls(),
        [Ask(1), Ask(3), Ask(4), Ask(5), Ask(6), Leave(6)]
    );
    assert_eq!(f.saved(1).await, (true, false));
    assert_eq!(f.saved(5).await, (false, false));
    assert_eq!(f.audited().await, 2, "only real departures are audited");

    // A short wait retries the same dialog, a long one returns the rest.
    f.rejoin().await;
    world.on(Leave(1), [flood(60)]);
    world.on(Ask(4), [flood(121)]);
    assert_eq!(
        f.leave(requests([1, 3, 4, 5])).await,
        [
            left(1),
            left(3),
            (4, Postponed, Some(refusal::FLOOD_WAIT), Some(121)),
            (5, Postponed, Some(refusal::FLOOD_WAIT), Some(121)),
        ]
    );
    assert_eq!(
        world.take_calls(),
        [Ask(1), Leave(1), Leave(1), Ask(3), Leave(3), Ask(4)]
    );
    assert_eq!(
        std::mem::take(&mut *clock.waits.lock().unwrap()),
        [60, 3, 3]
    );
    assert_eq!(f.saved(4).await, (true, false));
    assert_eq!(
        f.refused(requests([4]), true).await,
        Some(refusal::FLOOD_WAIT)
    );
    clock
        .now
        .send_modify(|at| *at += chrono::Duration::seconds(121));
    // Short waits are bounded together as well.
    world.on(Ask(4), (0..6).map(|_| flood(120)));
    assert_eq!(
        f.leave(requests([4])).await,
        [(4, Postponed, Some(refusal::FLOOD_WAIT), Some(120))]
    );
    clock
        .now
        .send_modify(|at| *at += chrono::Duration::seconds(121));

    // A refusal by Telegram concerns one dialog. A lost connection stops.
    f.rejoin().await;
    world.on(Leave(1), [fail(refusal::REJECTED)]);
    world.on(Leave(4), [fail(refusal::UNAVAILABLE)]);
    assert_eq!(
        f.leave(requests([1, 3, 4, 5])).await,
        [
            refused(1, refusal::REJECTED),
            left(3),
            refused(4, refusal::UNAVAILABLE),
            (5, Postponed, Some(refusal::UNAVAILABLE), None),
        ]
    );
    assert_eq!(
        world.take_calls(),
        [Ask(1), Leave(1), Ask(3), Leave(3), Ask(4), Leave(4), Ask(4)]
    );
    // A lost reply is not reported as a failure once Telegram confirms it.
    world.on(Leave(4), [Reply::Lost]);
    assert_eq!(f.leave(requests([4, 5])).await, [left(4), left(5)]);

    // A stale handle is refreshed by a single complete listing.
    f.rejoin().await;
    world.on(Ask(1), [fail(refusal::CHANNEL_INACCESSIBLE)]);
    world.on(Ask(3), [fail(refusal::CHANNEL_INACCESSIBLE)]);
    world.dialogs.lock().unwrap().remove(&4);
    assert_eq!(
        f.leave(requests([1, 3, 4])).await,
        [
            left(1),
            refused(3, refusal::CHANNEL_INACCESSIBLE),
            (4, AlreadyAbsent, None, None),
        ]
    );
    assert_eq!(world.take_calls(), [Ask(1), List, Ask(1), Leave(1), Ask(3)]);
    // A partial listing proves nothing about a dialog missing from it.
    world.peers.lock().unwrap().clear();
    world.truncated.store(true, Ordering::SeqCst);
    assert_eq!(
        f.leave(requests([5])).await,
        [(5, Postponed, Some(refusal::TRUNCATED), None)]
    );
    world.truncated.store(false, Ordering::SeqCst);

    // Cancelling keeps what was done. Meanwhile nothing else can start and
    // no dialog can become a source behind the confirmation.
    f.rejoin().await;
    world.on(Ask(3), [Reply::Hold]);
    app.leave(OPERATOR, requests([1, 3, 4]), true)
        .await
        .unwrap();
    world.held.notified().await;
    assert!(app.departures().running);
    assert_eq!(f.refused(requests([5]), true).await, Some(refusal::BUSY));
    for busy in [
        app.enable(4, true).await.unwrap_err(),
        app.enable_suggested(vec![4]).await.unwrap_err(),
        app.refresh().await.unwrap_err(),
    ] {
        assert_eq!(busy.validation_reason(), Some(refusal::BUSY));
    }
    app.cancel_leave().await.unwrap();
    assert_eq!(
        f.settled().await,
        [
            left(1),
            (3, Postponed, Some(refusal::CANCELLED), None),
            (4, Postponed, Some(refusal::CANCELLED), None),
        ]
    );
    assert_eq!(
        app.cancel_leave().await.unwrap_err().validation_reason(),
        Some(refusal::INVALID_STATE)
    );

    // Signing out drains the batch and forgets its names.
    world.on(Ask(3), [Reply::Hold]);
    app.leave(OPERATOR, requests([3]), true).await.unwrap();
    world.held.notified().await;
    app.logout(false).await.unwrap();
    assert!(!app.departures().running && app.departures().items.is_empty());
    assert!(!app.connection().await.unwrap().connected);
}

/// The saved list can be older than the account, so it never proves absence.
async fn saved_absence(h: &Harness) {
    use Call::{Ask, Leave, List};
    use LeaveStatus::AlreadyAbsent;
    let f = connected(h).await;
    let join = |id: i64, name| {
        let mut dialogs = f.world.dialogs.lock().unwrap();
        dialogs.insert(id, Standing::In(name));
    };
    f.app.enable(1, true).await.unwrap();
    for id in [1, 2, 3] {
        f.world.dialogs.lock().unwrap().remove(&id);
    }
    f.discover().await;
    assert_eq!(f.saved(1).await, (false, true));
    assert_eq!(f.saved(2).await, (false, false));
    // Two are joined again behind the saved list, the third is really gone.
    join(1, "Alpha");
    join(2, "Beta");
    // A dialog without a handle makes the batch read the live list first.
    f.world.peers.lock().unwrap().remove(&3);
    assert_eq!(
        f.leave(requests([1, 2, 3])).await,
        [
            // An absent source is read again as soon as it comes back.
            refused(1, refusal::LEAVE_SOURCE_UNCONFIRMED),
            left(2),
            (3, AlreadyAbsent, None, None),
        ]
    );
    assert_eq!(f.world.take_calls(), [List, Ask(1), Ask(2), Leave(2)]);
    assert_eq!(f.audited().await, 1);
    f.discover().await;
    assert_eq!(f.saved(1).await, (true, true));
    assert_eq!(f.saved(2).await, (false, false));
}

/// What could not be saved is never reported as done.
async fn unsaved(h: &Harness) {
    use LeaveStatus::{AlreadyAbsent, LeftUnsaved, Postponed};
    let f = connected(h).await;
    let revise = async |by: i64| {
        let sql = format!("UPDATE ps_telegram_account SET revision = revision + {by}");
        h.exec(&sql, vec![]).await;
    };
    f.world.on(Call::Leave(1), [Reply::Wait]);
    f.app.leave(OPERATOR, requests([1, 3]), true).await.unwrap();
    f.world.held.notified().await;
    revise(1).await;
    f.world.resume.notify_one();
    assert_eq!(
        f.settled().await,
        [
            (1, LeftUnsaved, Some(refusal::STORE), None),
            (3, Postponed, Some(refusal::STORE), None),
        ]
    );
    revise(-1).await;
    assert_eq!(f.saved(1).await, (true, false));
    assert_eq!(f.audited().await, 0);
    // Asking again brings the saved list up to date.
    assert_eq!(
        f.leave(requests([1])).await,
        [(1, AlreadyAbsent, None, None)]
    );
    assert_eq!(f.saved(1).await, (false, false));
}

/// A lost answer is settled by asking, and stays unknown when that fails.
async fn lost_answer(h: &Harness) {
    use Call::{Ask, Leave};
    use LeaveStatus::{Postponed, Unknown};
    let f = connected(h).await;
    let world = &f.world;
    world.on(Leave(1), [Reply::Lost]);
    world.on(Ask(1), [Reply::Pass, flood(60)]);
    assert_eq!(f.leave(requests([1, 2])).await, [left(1), left(2)]);
    assert_eq!(
        world.take_calls(),
        [Ask(1), Leave(1), Ask(1), Ask(1), Ask(2), Leave(2)]
    );
    assert_eq!(std::mem::take(&mut *f.clock.waits.lock().unwrap()), [60, 3]);
    assert_eq!(f.saved(1).await, (false, false));

    // Cancelling stops the batch, not the check of what already happened.
    world.on(Leave(3), [Reply::WaitLost]);
    world.on(Ask(3), [Reply::Pass, flood(60)]);
    f.app.leave(OPERATOR, requests([3, 4]), true).await.unwrap();
    world.held.notified().await;
    let (cancelled, ()) = tokio::join!(f.app.cancel_leave(), async {
        world.resume.notify_one();
    });
    cancelled.unwrap();
    assert_eq!(
        f.settled().await,
        [left(3), (4, Postponed, Some(refusal::CANCELLED), None)]
    );
    assert_eq!(f.saved(3).await, (false, false));
    world.take_calls();

    for (reply, code, seconds) in [
        (fail(refusal::UNAVAILABLE), refusal::TIMEOUT, None),
        (flood(121), refusal::FLOOD_WAIT, Some(121)),
    ] {
        f.rejoin().await;
        world.on(Leave(4), [Reply::Lost]);
        world.on(Ask(4), [Reply::Pass, reply]);
        assert_eq!(
            f.leave(requests([4, 5])).await,
            [
                (4, Unknown, Some(code), seconds),
                (5, Postponed, Some(code), seconds),
            ]
        );
        assert_eq!(world.take_calls(), [Ask(4), Leave(4), Ask(4)]);
        assert_eq!(f.saved(4).await, (true, false));
    }
    f.clock
        .now
        .send_modify(|at| *at += chrono::Duration::seconds(121));

    // Signing out does not wait for the check.
    f.rejoin().await;
    world.on(Leave(5), [Reply::Lost]);
    world.on(Ask(5), [Reply::Pass, Reply::Hold]);
    f.app.leave(OPERATOR, requests([5]), true).await.unwrap();
    world.held.notified().await;
    f.app.logout(false).await.unwrap();
    assert!(!f.app.departures().running);
}

macro_rules! scenarios {
    ($($name:ident: $sqlite:ident, $postgres:ident;)*) => {$(
        #[tokio::test]
        async fn $sqlite() {
            tokio::time::timeout(std::time::Duration::from_secs(90), async {
                $name(&Harness::sqlite_with_catalog().await).await;
            })
            .await
            .unwrap();
        }

        #[tokio::test]
        #[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
        async fn $postgres() {
            tokio::time::timeout(std::time::Duration::from_secs(90), async {
                let h = Harness::postgres_with_catalog(stringify!($postgres))
                    .await
                    .expect("isolated database");
                $name(&h).await;
                h.finish().await;
            })
            .await
            .unwrap();
        }
    )*};
}

scenarios! {
    batches: telegram_leave_sqlite, telegram_leave_postgres;
    saved_absence: telegram_leave_absence_sqlite, telegram_leave_absence_postgres;
    unsaved: telegram_leave_unsaved_sqlite, telegram_leave_unsaved_postgres;
    lost_answer: telegram_leave_lost_sqlite, telegram_leave_lost_postgres;
}
