//! `RequestResolver.persisted`. A resolver here is any async function from a batch of requests to
//! their `Exit`s, in the same order.

use std::future::Future;
use std::time::Duration;

use crate::Exit;
use crate::persistence::{Persistable, PersistableExit, Persistence, PersistenceStore};

/// `resolver` behind the store `store_id`, as Effect's `RequestResolver.persisted`: stored results
/// answer first, and the rest go to `resolver` in one batch. `time_to_live` picks how long each
/// new result stays: `None` until removed, zero not at all. Unlike Effect's, a request may fail
/// with any error its store can encode.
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
        resolver,
        store: persistence.make(store_id, time_to_live),
    }
}

/// What [`persisted`] returns.
pub struct Persisted<K: Persistable, F> {
    resolver: F,
    store: PersistenceStore<K>,
}

impl<K, F, Fut> Persisted<K, F>
where
    K: Persistable + Clone,
    F: Fn(Vec<K>) -> Fut,
    Fut: Future<Output = Vec<PersistableExit<K>>>,
{
    pub async fn run(&self, request: K) -> PersistableExit<K> {
        let mut exits = self.run_all(vec![request]).await;
        exits.remove(0)
    }

    /// The `Exit` of each request, in order.
    pub async fn run_all(&self, requests: Vec<K>) -> Vec<PersistableExit<K>> {
        let mut exits: Vec<_> = requests.iter().map(|key| self.store.get(key)).collect();
        let missing: Vec<usize> = (0..requests.len())
            .filter(|&i| exits[i].is_none())
            .collect();
        if missing.is_empty() {
            return exits.into_iter().flatten().collect();
        }
        let batch = missing.iter().map(|&i| requests[i].clone()).collect();
        let mut answers = (self.resolver)(batch).await.into_iter();
        for i in missing {
            exits[i] = Some(match answers.next() {
                Some(exit) => {
                    // A broken cache counts as empty: a result that won't encode is still answered.
                    let _ = self.store.set(&requests[i], &exit);
                    exit
                }
                None => Exit::die("the resolver answered fewer requests than it was given"),
            });
        }
        exits.into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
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

    #[tokio::test]
    async fn answers_from_the_store_and_keeps_what_its_ttl_allows() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let resolver = {
            let asked = Arc::clone(&asked);
            move |batch: Vec<GetProject>| {
                asked
                    .lock()
                    .unwrap()
                    .push(batch.iter().map(|r| r.0).collect::<Vec<_>>());
                let exits = batch
                    .iter()
                    .map(|r| match r.0 {
                        "sodium" => Exit::succeed("Sodium".to_owned()),
                        "offline" => Exit::fail(ProjectError::Offline),
                        _ => Exit::fail(ProjectError::ProjectNotFound),
                    })
                    .collect();
                async move { exits }
            }
        };
        let persistence = Persistence::new(BackingPersistence::memory());
        let projects = persisted(resolver, &persistence, "modrinth", |exit, _| {
            if *exit == Exit::fail(ProjectError::Offline) {
                Some(Duration::ZERO)
            } else {
                Some(Duration::from_secs(300))
            }
        });

        let requests = || {
            vec![
                GetProject("sodium"),
                GetProject("missing"),
                GetProject("offline"),
            ]
        };
        let first = projects.run_all(requests()).await;
        let second = projects.run_all(requests()).await;
        assert_eq!(first, second);
        assert_eq!(
            first,
            vec![
                Exit::succeed("Sodium".to_owned()),
                Exit::fail(ProjectError::ProjectNotFound),
                Exit::fail(ProjectError::Offline),
            ]
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![vec!["sodium", "missing", "offline"], vec!["offline"]]
        );
    }

    #[tokio::test]
    async fn a_request_the_resolver_leaves_out_dies_and_is_not_stored() {
        let persistence = Persistence::new(BackingPersistence::memory());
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
        assert_eq!(
            persistence
                .make("modrinth", |_, _| None)
                .get(&GetProject("a")),
            None
        );
    }
}
