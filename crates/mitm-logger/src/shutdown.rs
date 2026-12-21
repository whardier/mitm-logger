//! Signal handling and the ordered shutdown hook registry.
//!
//! The first SIGINT or SIGTERM cancels the [`CancellationToken`] and runs the registered
//! hooks in registration order, then [`Shutdown::run`] returns [`EXIT_OK`]. A second signal
//! while the hooks run drops them, logs one `warn` entry, and returns [`EXIT_INTERRUPTED`].

use std::future::Future;
use std::io;
use std::pin::Pin;

use tokio_util::sync::CancellationToken;

/// Exit status after a completed shutdown (Requirement 5 criterion 4).
pub const EXIT_OK: i32 = 0;

/// Exit status when a second signal abandons the shutdown (Requirement 5 criterion 7).
pub const EXIT_INTERRUPTED: i32 = 130;

/// A termination signal that starts or abandons shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
}

/// A source of termination signals. Tests drive it with a channel.
pub trait SignalSource {
    /// Wait for the next signal.
    fn next(&mut self) -> impl Future<Output = Signal> + Send;
}

/// The boxed future that a shutdown hook returns.
pub type HookFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

type Hook = Box<dyn FnOnce() -> HookFuture + Send>;

/// Operating system signals: SIGINT and SIGTERM.
#[cfg(unix)]
pub struct OsSignals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl OsSignals {
    /// Install the SIGINT and SIGTERM handlers. Must run inside a tokio runtime.
    pub fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }
}

#[cfg(unix)]
impl SignalSource for OsSignals {
    async fn next(&mut self) -> Signal {
        tokio::select! {
            _ = self.interrupt.recv() => Signal::Interrupt,
            _ = self.terminate.recv() => Signal::Terminate,
        }
    }
}

/// A source of SIGHUP requests. SIGHUP never starts a shutdown; it rotates the journal.
pub trait HangupSource {
    /// Wait for the next SIGHUP.
    fn next(&mut self) -> impl Future<Output = ()> + Send;
}

/// The operating system SIGHUP.
#[cfg(unix)]
pub struct OsHangups {
    hangup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl OsHangups {
    /// Install the SIGHUP handler. Must run inside a tokio runtime.
    pub fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            hangup: signal(SignalKind::hangup())?,
        })
    }
}

#[cfg(unix)]
impl HangupSource for OsHangups {
    async fn next(&mut self) {
        // `recv` returns None only when the driver is gone; then no SIGHUP can arrive.
        if self.hangup.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

/// The ordered registry of async shutdown hooks and the cancellation token.
pub struct Shutdown {
    token: CancellationToken,
    hooks: Vec<(String, Hook)>,
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl Shutdown {
    pub fn new() -> Self {
        Self {
            token: CancellationToken::new(),
            hooks: Vec::new(),
        }
    }

    /// A handle that is cancelled by the first signal.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the token is used by the relay spec")
    )]
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    /// Append a hook. Hooks run one at a time, in registration order.
    pub fn register<F, Fut>(&mut self, name: impl Into<String>, hook: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.hooks.push((
            name.into(),
            Box::new(move || Box::pin(hook()) as HookFuture),
        ));
    }

    /// Wait for the first signal, cancel the token, and run the hooks. Returns the exit status.
    pub async fn run<S: SignalSource>(self, source: &mut S) -> i32 {
        let first = source.next().await;
        tracing::info!(signal = ?first, "shutdown started");
        self.token.cancel();
        self.run_hooks(source).await
    }

    /// Cancel the token and run the hooks without waiting for a first signal.
    pub async fn run_hooks<S: SignalSource>(self, source: &mut S) -> i32 {
        self.token.cancel();
        let hooks = self.hooks;
        let all_hooks = async move {
            for (name, hook) in hooks {
                tracing::debug!(hook = %name, "running shutdown hook");
                hook().await;
            }
        };
        tokio::select! {
            () = all_hooks => EXIT_OK,
            second = source.next() => {
                tracing::warn!(signal = ?second, "second signal during shutdown, abandoning hooks");
                EXIT_INTERRUPTED
            }
        }
    }
}
