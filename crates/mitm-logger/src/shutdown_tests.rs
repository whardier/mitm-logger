//! Example tests for `shutdown` with a channel signal source. No real signals are raised.
//!
//! Validates: Requirements 5.4, 5.7.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use crate::shutdown::{EXIT_INTERRUPTED, EXIT_OK, Shutdown, Signal, SignalSource};

/// A signal source fed by a channel. When the sender is gone it waits forever.
struct ChannelSignals {
    rx: mpsc::UnboundedReceiver<Signal>,
}

impl SignalSource for ChannelSignals {
    async fn next(&mut self) -> Signal {
        match self.rx.recv().await {
            Some(signal) => signal,
            None => std::future::pending().await,
        }
    }
}

fn channel_signals() -> (mpsc::UnboundedSender<Signal>, ChannelSignals) {
    let (tx, rx) = mpsc::unbounded_channel();
    (tx, ChannelSignals { rx })
}

#[tokio::test]
async fn second_signal_abandons_a_hook_that_never_completes() {
    let (tx, mut source) = channel_signals();
    let mut shutdown = Shutdown::new();
    let token = shutdown.token();
    shutdown.register("stuck", std::future::pending::<()>);
    tx.send(Signal::Interrupt).expect("send first signal");
    tx.send(Signal::Terminate).expect("send second signal");

    let status = shutdown.run(&mut source).await;

    assert_eq!(status, EXIT_INTERRUPTED);
    assert_eq!(status, 130);
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn normal_hook_list_completes_with_status_zero_in_order() {
    let (tx, mut source) = channel_signals();
    let order = Arc::new(Mutex::new(Vec::new()));
    let mut shutdown = Shutdown::new();
    let token = shutdown.token();
    for name in ["first", "second", "third"] {
        let order = Arc::clone(&order);
        shutdown.register(name, move || async move {
            order.lock().expect("lock order").push(name);
        });
    }
    tx.send(Signal::Terminate).expect("send signal");

    let status = shutdown.run(&mut source).await;

    assert_eq!(status, EXIT_OK);
    assert!(token.is_cancelled());
    assert_eq!(
        *order.lock().expect("lock order"),
        vec!["first", "second", "third"]
    );
}

#[tokio::test]
async fn empty_hook_list_returns_zero() {
    let (tx, mut source) = channel_signals();
    tx.send(Signal::Interrupt).expect("send signal");
    assert_eq!(Shutdown::new().run(&mut source).await, EXIT_OK);
}
