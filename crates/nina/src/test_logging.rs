//! Test-only logging support: installs a `tracing` subscriber inside a test binary when
//! `NINA_LOG` or `RUST_LOG` is set, so `mise run test:rust --log <FILTER>` actually streams
//! structured events from the code under test.
//!
//! Production binaries install their subscriber via [`crate::logging::init_logging`] in
//! `main()`. Integration tests run in their own process without `main()`, so they call
//! [`init_test_logging`] once at the start of the test. Libraries still never install a
//! subscriber; they only emit events.

use tracing_subscriber::layer::SubscriberExt as _;

/// Installs a stderr `tracing` subscriber for this test process if `NINA_LOG` or `RUST_LOG`
/// is set and no subscriber is installed yet. Safe to call from every test in a binary:
/// the first call wins, later calls are no-ops. Returns `true` if logging is active.
///
/// # Panics
/// Never panics: a missing env var, an unparseable filter, or an already-installed global
/// default all return `false` instead.
#[must_use]
pub fn init_test_logging() -> bool {
    let Some(filter) = std::env::var("NINA_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .filter(|f| !f.trim().is_empty())
    else {
        return false;
    };
    let Ok(filter) = tracing_subscriber::EnvFilter::try_new(&filter) else {
        return false;
    };
    let subscriber = tracing_subscriber::registry().with(filter).with(
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_target(false)
            .compact(),
    );
    // A global default can only be set once per process; the second test to get here keeps
    // the first subscriber, which is exactly what we want.
    tracing::subscriber::set_global_default(subscriber).is_ok()
}
