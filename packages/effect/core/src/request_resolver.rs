//! `RequestResolver.persisted`. A resolver here is any async function from a batch of requests to
//! their `Exit`s, in the same order.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;

use crate::persistence::{Persistable, PersistableExit, Persistence, PersistenceStore};
use crate::{Exit, Fiber, Never};

/// `resolver` behind the store `store_id`, as Effect's `RequestResolver.persisted`: stored results
/// answer first, and the rest go to `resolver` in one batch. `time_to_live` picks how long each
/// new result stays: `None` until removed, zero not at all. Unlike Effect's, a request may fail
/// with any error its store can encode, so a store that can't be read counts as empty instead of
/// failing the request; both languages answer even when the store can't be written.
///
/// Equal requests are not merged, in one batch or between callers, as in Effect: each is asked.
pub fn persisted<K, F, Fut>(
    resolver: F,
    persistence: &Persistence,
    store_id: &str,
    time_to_live: impl Fn(&PersistableExit<K>, &K) -> Option<Duration> + Send + Sync + 'static,
) -> Persisted<K, F>
where
    K: Persistable,
    F: Fn(Vec<K>) -> Fut,
    Fut: Future<Output = Vec<PersistableExit<K>>>,
{
    Persisted {
        resolver: Arc::new(resolver),
        store: persistence.make(store_id, time_to_live),
        revalidate: None,
    }
}

/// What [`persisted`] returns.
pub struct Persisted<K: Persistable, F> {
    resolver: Arc<F>,
    store: PersistenceStore<K>,
    revalidate: Option<Revalidate<K>>,
}

type IsStale<K> = dyn Fn(&PersistableExit<K>, &K) -> bool + Send + Sync;
/// Starts the batch at once. Dropping the future leaves it running.
type Start<K> =
    dyn Fn(Vec<K>) -> BoxFuture<'static, Exit<Vec<PersistableExit<K>>, Never>> + Send + Sync;

struct Revalidate<K: Persistable> {
    is_stale: Box<IsStale<K>>,
    start: Box<Start<K>>,
}

impl<K, F, Fut> Persisted<K, F>
where
    K: Persistable + Clone,
    F: Fn(Vec<K>) -> Fut,
    Fut: Future<Output = Vec<PersistableExit<K>>>,
{
    /// Effect's `staleWhileRevalidate`: a stored result `is_stale` picks still answers, and its
    /// request is resolved again. The new result replaces it unless `time_to_live` is zero for it,
    /// so give a failure zero to keep the old answer.
    ///
    /// Each batch then runs in a fiber of its own, as Effect's do: a caller that is dropped leaves
    /// it running, and a program that stops ends it part way, leaving the old answer stored.
    pub fn stale_while_revalidate(
        self,
        is_stale: impl Fn(&PersistableExit<K>, &K) -> bool + Send + Sync + 'static,
    ) -> Self
    where
        K: Persistable<Success: Send + Sync, Error: Send + Sync> + Send + Sync + 'static,
        F: Send + Sync + 'static,
        Fut: Send + 'static,
    {
        let (resolver, store) = (Arc::clone(&self.resolver), self.store.clone());
        let start = move |batch| {
            let (resolver, store) = (Arc::clone(&resolver), store.clone());
            let fiber = Fiber::spawn(async move { Ok(resolve(&*resolver, &store, batch).await) });
            Box::pin(fiber.join()) as BoxFuture<'static, _>
        };
        Self {
            revalidate: Some(Revalidate {
                is_stale: Box::new(is_stale),
                start: Box::new(start),
            }),
            ..self
        }
    }

    pub async fn run(&self, request: K) -> PersistableExit<K> {
        let mut exits = self.run_all(vec![request]).await;
        exits.remove(0)
    }

    /// The `Exit` of each request, in order. With a stale one, a request the store misses waits
    /// for the one batch that resolves both.
    pub async fn run_all(&self, requests: Vec<K>) -> Vec<PersistableExit<K>> {
        let stored = self.store.get_many(&requests).await;
        let mut exits = stored.unwrap_or_else(|error| {
            tracing::warn!(%error, cause = ?error.cause, "a persisted request asks past its store");
            requests.iter().map(|_| None).collect()
        });
        let leftover: Vec<usize> = (0..requests.len())
            .filter(|&i| match (&exits[i], &self.revalidate) {
                (None, _) => true,
                (Some(exit), Some(revalidate)) => (revalidate.is_stale)(exit, &requests[i]),
                (Some(_), None) => false,
            })
            .collect();
        if !leftover.is_empty() {
            let batch: Vec<K> = leftover.iter().map(|&i| requests[i].clone()).collect();
            let answers = match &self.revalidate {
                None => resolve(&*self.resolver, &self.store, batch).await,
                Some(revalidate) => {
                    let answers = (revalidate.start)(batch);
                    if exits.iter().all(Option::is_some) {
                        return exits.into_iter().flatten().collect();
                    }
                    match answers.await {
                        Exit::Success { value } => value,
                        Exit::Failure { cause } => leftover
                            .iter()
                            .map(|_| Exit::Failure {
                                cause: cause.clone().map_error(|never| match never {}),
                            })
                            .collect(),
                    }
                }
            };
            for (i, answer) in leftover.into_iter().zip(answers) {
                exits[i].get_or_insert(answer);
            }
        }
        exits.into_iter().flatten().collect()
    }
}

/// Asks `resolver` for `batch` and stores what it answered. One exit per request.
async fn resolve<K, F, Fut>(
    resolver: &F,
    store: &PersistenceStore<K>,
    batch: Vec<K>,
) -> Vec<PersistableExit<K>>
where
    K: Persistable + Clone,
    F: Fn(Vec<K>) -> Fut,
    Fut: Future<Output = Vec<PersistableExit<K>>>,
{
    let size = batch.len();
    let answers = resolver(batch.clone()).await;
    let answered: Vec<_> = batch.into_iter().zip(answers).collect();
    if let Err(error) = store.set_many(&answered).await {
        tracing::warn!(%error, cause = ?error.cause, "the results of persisted requests were not stored");
    }
    let mut exits: Vec<_> = answered.into_iter().map(|(_, exit)| exit).collect();
    exits.resize_with(size, || {
        Exit::die("the resolver answered fewer requests than it was given")
    });
    exits
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use tokio::sync::Semaphore;

    use super::*;
    use crate::persistence::tests::{backings, broken, watched, written};
    use crate::persistence::{BackingPersistence, PrimaryKey};

    #[derive(Clone, Debug)]
    struct GetProject(&'static str);

    impl PrimaryKey for GetProject {
        fn primary_key(&self) -> String {
            format!("GetProject:{}", self.0)
        }
    }

    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(tag = "_tag")]
    enum ProjectError {
        ProjectNotFound,
        Offline,
    }

    impl Persistable for GetProject {
        type Success = String;
        type Error = ProjectError;
    }

    type ProjectExit = PersistableExit<GetProject>;
    type Asked = Arc<Mutex<Vec<Vec<&'static str>>>>;

    const FRESH: Option<Duration> = Some(Duration::from_secs(300));

    fn title(title: &str) -> ProjectExit {
        Exit::succeed(title.to_owned())
    }

    /// Answers each project with `answer`, once `gate` has a permit for its batch.
    fn resolver(
        gate: Arc<Semaphore>,
        answer: impl Fn(&str) -> ProjectExit,
    ) -> (
        Asked,
        impl Fn(Vec<GetProject>) -> BoxFuture<'static, Vec<ProjectExit>>,
    ) {
        let asked = Asked::default();
        let log = Arc::clone(&asked);
        let resolver = move |batch: Vec<GetProject>| {
            log.lock()
                .unwrap()
                .push(batch.iter().map(|r| r.0).collect());
            let exits = batch.iter().map(|r| answer(r.0)).collect();
            let gate = Arc::clone(&gate);
            let answer = async move {
                gate.acquire().await.unwrap().forget();
                exits
            };
            Box::pin(answer) as BoxFuture<'static, _>
        };
        (asked, resolver)
    }

    fn open() -> Arc<Semaphore> {
        Arc::new(Semaphore::new(1000))
    }

    fn keep_all_but_offline(exit: &ProjectExit, _: &GetProject) -> Option<Duration> {
        match *exit == Exit::fail(ProjectError::Offline) {
            true => Some(Duration::ZERO),
            false => FRESH,
        }
    }

    #[tokio::test]
    async fn answers_from_the_store_and_keeps_what_its_ttl_allows() {
        for backing in backings().await {
            let (asked, resolver) = resolver(open(), |project| match project {
                "sodium" => title("Sodium"),
                "offline" => Exit::fail(ProjectError::Offline),
                _ => Exit::fail(ProjectError::ProjectNotFound),
            });
            let persistence = Persistence::new(backing);
            let projects = persisted(resolver, &persistence, "modrinth", keep_all_but_offline);

            let requests = || ["sodium", "missing", "offline"].map(GetProject).to_vec();
            let first = projects.run_all(requests()).await;
            let second = projects.run_all(requests()).await;
            assert_eq!(first, second);
            assert_eq!(
                first,
                vec![
                    title("Sodium"),
                    Exit::fail(ProjectError::ProjectNotFound),
                    Exit::fail(ProjectError::Offline),
                ]
            );
            assert_eq!(
                *asked.lock().unwrap(),
                vec![vec!["sodium", "missing", "offline"], vec!["offline"]]
            );
        }
    }

    #[tokio::test]
    async fn asks_once_for_what_a_batch_misses_without_merging_equal_requests() {
        for backing in backings().await {
            let (asked, resolver) = resolver(open(), title);
            let persistence = Persistence::new(backing);
            let projects = persisted(resolver, &persistence, "modrinth", |_, _| None);
            projects.run(GetProject("b")).await;
            let batch = ["a", "b", "c", "a"];
            assert_eq!(
                projects.run_all(batch.map(GetProject).to_vec()).await,
                batch.map(title)
            );
            assert_eq!(*asked.lock().unwrap(), vec![vec!["b"], vec!["a", "c", "a"]]);
        }
    }

    #[tokio::test]
    async fn a_request_the_resolver_leaves_out_dies_and_is_not_stored() {
        for backing in backings().await {
            let persistence = Persistence::new(backing);
            let projects = persisted(
                |_: Vec<GetProject>| async { Vec::new() },
                &persistence,
                "modrinth",
                |_, _| None,
            );
            assert!(matches!(
                projects.run(GetProject("a")).await,
                Exit::Failure { .. }
            ));
            let store = persistence.make("modrinth", |_, _| None);
            assert_eq!(store.get(&GetProject("a")).await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn an_entry_that_no_longer_decodes_is_asked_again() {
        for backing in backings().await {
            let raw = backing.make("modrinth");
            raw.set("GetProject:a", serde_json::json!(1), None)
                .await
                .unwrap();
            let (asked, resolver) = resolver(open(), title);
            let persistence = Persistence::new(backing);
            let projects = persisted(resolver, &persistence, "modrinth", |_, _| None);
            for _ in 0..2 {
                assert_eq!(projects.run(GetProject("a")).await, title("a"));
            }
            assert_eq!(asked.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn a_store_that_fails_still_answers() {
        // A resolver may borrow, and what runs it is still `Send`.
        let asked = Mutex::new(0);
        let resolver = |batch: Vec<GetProject>| {
            *asked.lock().unwrap() += 1;
            async move { batch.iter().map(|r| title(r.0)).collect() }
        };
        let persistence = Persistence::new(broken());
        let projects = persisted(resolver, &persistence, "modrinth", |_, _| None);
        let run: Pin<Box<dyn Future<Output = _> + Send>> = Box::pin(projects.run(GetProject("a")));
        assert_eq!(run.await, title("a"));
        assert_eq!(*asked.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_resolver_that_panics_in_its_own_fiber_is_a_defect_of_each_request() {
        let (_, resolver) = resolver(open(), |_| panic!("no answer"));
        let persistence = Persistence::new(BackingPersistence::memory());
        let projects = persisted(resolver, &persistence, "modrinth", |_, _| None)
            .stale_while_revalidate(|_, _| true);
        let exits = projects.run_all(["a", "b"].map(GetProject).to_vec()).await;
        assert_eq!(exits.len(), 2);
        for exit in exits {
            assert!(exit.into_result().unwrap_err().has_dies());
        }
    }

    #[tokio::test]
    async fn a_stale_answer_comes_at_once_and_its_refresh_is_stored() {
        for backing in backings().await {
            let (backing, mut stored) = watched(backing);
            let persistence = Persistence::new(backing);
            let store = persistence.make("modrinth", |_, _| None);
            store.set(&GetProject("a"), &title("old")).await.unwrap();
            written(&mut stored).await;

            let gate = Arc::new(Semaphore::new(0));
            let (asked, resolver) = resolver(Arc::clone(&gate), |_| title("new"));
            let projects = persisted(resolver, &persistence, "modrinth", |_, _| None)
                .stale_while_revalidate(|exit, _| *exit == title("old"));
            // The resolver has not answered yet.
            let answer =
                tokio::time::timeout(Duration::from_secs(10), projects.run(GetProject("a")));
            assert_eq!(answer.await.unwrap(), title("old"));
            drop(projects);

            gate.add_permits(1);
            written(&mut stored).await;
            assert_eq!(
                store.get(&GetProject("a")).await.unwrap(),
                Some(title("new"))
            );
            assert_eq!(*asked.lock().unwrap(), vec![vec!["a"]]);
        }
    }

    #[tokio::test]
    async fn a_dropped_caller_leaves_a_batch_of_stale_and_missing_running() {
        for backing in backings().await {
            let (backing, mut stored) = watched(backing);
            let persistence = Persistence::new(backing);
            let store = persistence.make("modrinth", |_, _| None);
            store.set(&GetProject("a"), &title("old")).await.unwrap();
            written(&mut stored).await;

            let gate = Arc::new(Semaphore::new(0));
            let (asked, resolver) = resolver(Arc::clone(&gate), |_| title("new"));
            let projects = persisted(resolver, &persistence, "modrinth", |_, _| None)
                .stale_while_revalidate(|exit, _| *exit == title("old"));
            let both = || ["a", "b"].map(GetProject).to_vec();
            tokio::select! {
                _ = projects.run_all(both()) => panic!("b has no answer yet"),
                () = async {
                    while asked.lock().unwrap().is_empty() {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
            gate.add_permits(1);
            written(&mut stored).await;
            assert_eq!(
                store.get_many(&both()).await.unwrap(),
                [Some(title("new")), Some(title("new"))]
            );

            // Waited for, the stale one still gives its old answer.
            store.set(&GetProject("a"), &title("old")).await.unwrap();
            store.remove(&GetProject("b")).await.unwrap();
            gate.add_permits(1);
            assert_eq!(projects.run_all(both()).await, [title("old"), title("new")]);
            assert_eq!(*asked.lock().unwrap(), vec![vec!["a", "b"]; 2]);
        }
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_old_answer_when_its_ttl_is_zero() {
        for backing in backings().await {
            let (backing, mut stored) = watched(backing);
            let persistence = Persistence::new(backing);
            let store = persistence.make("modrinth", |_, _| None);
            let requests = ["offline", "gone", "fresh"].map(GetProject);
            for request in &requests {
                store.set(request, &title("old")).await.unwrap();
                written(&mut stored).await;
            }
            let (_, resolver) = resolver(open(), |project| match project {
                "offline" => Exit::fail(ProjectError::Offline),
                "gone" => Exit::fail(ProjectError::ProjectNotFound),
                _ => title("new"),
            });
            let projects = persisted(resolver, &persistence, "modrinth", keep_all_but_offline)
                .stale_while_revalidate(|_, _| true);
            let answers = projects.run_all(requests.to_vec()).await;
            assert_eq!(answers, ["old", "old", "old"].map(title));
            written(&mut stored).await;
            assert_eq!(
                store.get_many(&requests).await.unwrap(),
                [
                    Some(title("old")),
                    Some(Exit::fail(ProjectError::ProjectNotFound)),
                    Some(title("new"))
                ]
            );
        }
    }
}
