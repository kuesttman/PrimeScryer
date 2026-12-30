use std::cell::Cell;
use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use reqwest::{Method, Request};
use tokio::sync::OnceCell;

type ReadEntry<V, E> = Arc<OnceCell<Result<V, E>>>;

/// Shares reads within one proof. The caller bounds the keys by the depth or
/// page limits of that proof and drops the cache before collecting fresh evidence.
pub struct ProofReads<K, V, E> {
    entries: Mutex<HashMap<K, ReadEntry<V, E>>>,
}

impl<K, V, E> Default for ProofReads<K, V, E> {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone, E: Clone> ProofReads<K, V, E> {
    pub async fn read(&self, key: K, fetch: impl Future<Output = Result<V, E>>) -> Result<V, E> {
        let entry = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key.clone())
            .or_default()
            .clone();
        let result = entry.get_or_init(|| fetch).await;
        if result.is_err() {
            // Concurrent waiters of this read see its result. Later reads get
            // a new entry, and an old waiter cannot remove that replacement.
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if entries
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(&entry, current))
            {
                entries.remove(&key);
            }
        }
        result.clone()
    }
}

tokio::task_local! {
    static PHASE: Phase;
}

struct Phase {
    name: &'static str,
    started: Instant,
    gets: Cell<u32>,
    lists: Cell<u32>,
    posts: Cell<u32>,
    patches: Cell<u32>,
}

impl Phase {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            started: Instant::now(),
            gets: Cell::default(),
            lists: Cell::default(),
            posts: Cell::default(),
            patches: Cell::default(),
        }
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        tracing::debug!(
            phase = self.name,
            duration_ms = self.started.elapsed().as_millis() as u64,
            gets = self.gets.get(),
            lists = self.lists.get(),
            posts = self.posts.get(),
            patches = self.patches.get(),
            "Drive intake effect phase"
        );
    }
}

/// Count Drive HTTP attempts (including retries and continuation pages) while
/// applying one phase of one intake effect on the current task.
pub async fn measure_proof_phase<T>(name: &'static str, call: impl Future<Output = T>) -> T {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return call.await;
    }
    PHASE.scope(Phase::new(name), call).await
}

pub(crate) fn record_request(request: &Request) {
    let _ = PHASE.try_with(|phase| {
        let counter = match *request.method() {
            Method::GET if request.url().path().ends_with("/files") => &phase.lists,
            Method::GET => &phase.gets,
            Method::POST if request.url().path().ends_with("/files") => &phase.posts,
            Method::PATCH => &phase.patches,
            _ => return,
        };
        counter.set(counter.get() + 1);
    });
}

#[cfg(test)]
mod tests {
    use std::future::{poll_fn, ready};
    use std::pin::pin;
    use std::task::Poll;
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::ProofReads;

    #[test]
    fn phase_counts_only_folder_creation_posts() {
        use super::{Method, PHASE, Phase, Request, record_request};

        PHASE.sync_scope(Phase::new("dispatch"), || {
            for (path, posts) in [
                ("token", 0),
                ("drive/v3/files/id/copy", 0),
                ("drive/v3/files", 1),
            ] {
                let url = format!("https://example.invalid/{path}").parse().unwrap();
                record_request(&Request::new(Method::POST, url));
                PHASE.with(|phase| assert_eq!(phase.posts.get(), posts));
            }
        });
    }

    #[tokio::test]
    async fn concurrent_reads_share_one_failure_and_later_reads_start_afresh() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let proof = ProofReads::default();
            let (reply, pending) = oneshot::channel();
            let mut first = pin!(proof.read("same listing", async { pending.await.unwrap() }));
            let mut waiting = pin!(proof.read("same listing", async {
                panic!("the same read is already in flight");
            }));
            poll_fn(|cx| {
                use std::future::Future;

                assert!(first.as_mut().poll(cx).is_pending());
                assert!(waiting.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            reply.send(Err("unavailable")).unwrap();
            assert_eq!(first.await, Err("unavailable"));
            assert_eq!(waiting.await, Err("unavailable"));
            assert_eq!(proof.read("same listing", ready(Ok(1))).await, Ok(1));
            assert_eq!(
                ProofReads::default()
                    .read("same listing", ready(Ok::<_, &str>(2)))
                    .await,
                Ok(2),
            );
        })
        .await
        .expect("the read and its waiter must finish");
    }
}
