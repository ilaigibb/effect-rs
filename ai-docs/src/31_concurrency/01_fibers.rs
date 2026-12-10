//! @title A background job with Fiber, clock and SubscriptionRef
//!
//! A service that refreshes a value in the background. `Fiber::spawn` is `Effect.forkChild`:
//! interrupting the fiber waits for its cleanup. `SubscriptionRef` is Effect's: a value whose
//! changes are a stream. `rsfx::clock` is the `Clock` a test can drive.
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use rsfx::{Exit, Fiber, Never, SubscriptionRef, clock, ensuring};

/// When the todos were last synced. Readers watch `last_sync.changes()`.
struct SyncService {
    last_sync: SubscriptionRef<Option<SystemTime>>,
    job: Fiber<(), Never>,
}

impl SyncService {
    fn start(every: Duration) -> Self {
        let last_sync = SubscriptionRef::new(None);
        let job = Fiber::spawn({
            let last_sync = last_sync.clone();
            let work = async move {
                loop {
                    // Under `@rsfx/vitest`, this sleep follows the test's `TestClock`.
                    clock::sleep(every).await;
                    last_sync.set(Some(clock::now()));
                }
            };
            // Runs however the fiber ends, and `interrupt` waits for it, as `Effect.ensuring`.
            ensuring(work, async { println!("sync stopped") })
        });
        Self { last_sync, job }
    }

    /// Interrupts the job and waits until its cleanup has run, as `Fiber.interrupt`.
    async fn stop(self) {
        // The job never ends on its own, so its `Exit` is always an interrupt.
        if let Exit::Failure { cause } = self.job.interrupt().await {
            assert!(cause.is_interrupted_only());
        }
    }
}

#[tokio::main]
async fn main() {
    let sync = SyncService::start(Duration::from_millis(10));
    // `changes` starts with the current value, then each new one.
    let seen: Vec<_> = sync.last_sync.changes().take(3).collect().await;
    println!("saw {} values", seen.len());
    sync.stop().await;
}
