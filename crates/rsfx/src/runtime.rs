//! The part of `effect/Runtime`'s `runMain` that decides when a program stops.

use std::sync::OnceLock;

use tokio::sync::watch;

use crate::testing;

/// Resolves once the program is asked to stop: on Ctrl-C, or in [test mode](testing::is_enabled)
/// when the test closes the program's stdin, which is how `@rsfx/testing` stops it on every
/// platform. Stop serving, then wait for cleanup, such as `RpcServer::shutdown`:
///
/// ```ignore
/// tokio::select! {
///     served = HttpServer::bind("127.0.0.1:0").await?.serve(router) => served?,
///     () = rsfx::shutdown_signal() => {}
/// }
/// server.shutdown().await;
/// ```
pub async fn shutdown_signal() {
    let ctrl_c = async {
        // Without signal support only the other source can stop the program.
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    if testing::is_enabled() {
        tokio::select! {
            () = ctrl_c => {}
            () = stdin_closed() => {}
        }
    } else {
        ctrl_c.await;
    }
}

async fn stdin_closed() {
    static CLOSED: OnceLock<watch::Receiver<bool>> = OnceLock::new();
    let mut closed = CLOSED
        .get_or_init(|| {
            let (sender, receiver) = watch::channel(false);
            // A blocking read on its own thread: tokio's stdin would hold a blocking-pool thread.
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
                let _ = sender.send(true);
            });
            receiver
        })
        .clone();
    let _ = closed.wait_for(|closed| *closed).await;
}
