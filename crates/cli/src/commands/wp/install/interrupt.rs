//! Ctrl-C during `wp install`'s build (plan P8.6). Without a handler,
//! `SIGINT` ends the process at once and leaves the build's private
//! temporary directory (`$TMPDIR/apvm-deploy-*`) behind; with one, the
//! build is dropped (its commands killed, the directory removed) and the
//! command ends with exit 130. No site is locked or staged at that point.
//!
//! Tokio cannot give `SIGINT` its default behavior back once it listens
//! (the handler stays for the whole process), so [`Interrupt::release`]
//! makes a later Ctrl-C end the process with exit 130, as the default
//! would, instead of being swallowed during the apply.

use std::future::pending;

/// What stops a build before any site changes.
pub trait Interrupt {
    /// Wait for the interruption; never ends when none can come.
    async fn wait(&mut self);

    /// The build ended (built, failed or interrupted): a later
    /// interruption is no longer the build's.
    fn release(&mut self);
}

/// Ctrl-C on the terminal. It listens from the first [`Interrupt::wait`]
/// on, so only a build that runs replaces the default `SIGINT` behavior.
#[derive(Default)]
pub struct CtrlC {
    /// The listener, once [`Interrupt::wait`] made it (`None` before, or
    /// when it could not be made: the build then cannot be interrupted
    /// gracefully, and Ctrl-C keeps its default behavior).
    listener: Option<Listener>,
}

impl Interrupt for CtrlC {
    async fn wait(&mut self) {
        if self.listener.is_none() {
            self.listener = Listener::new();
        }
        let came = match &mut self.listener {
            Some(listener) => listener.recv().await,
            None => false,
        };
        if !came {
            // No listener, or its stream ended: nothing can interrupt.
            pending::<()>().await;
        }
    }

    fn release(&mut self) {
        let Some(mut listener) = self.listener.take() else {
            return;
        };
        // Runs while the command awaits (the apply's I/O); the runtime
        // drops it when the command ends.
        tokio::spawn(async move {
            if listener.recv().await {
                std::process::exit(i32::from(crate::commands::inventory::INTERRUPTED_EXIT));
            }
        });
    }
}

/// The platform's Ctrl-C stream.
struct Listener {
    /// `SIGINT`.
    #[cfg(unix)]
    signal: tokio::signal::unix::Signal,
    /// The console's Ctrl-C.
    #[cfg(windows)]
    signal: tokio::signal::windows::CtrlC,
}

impl Listener {
    /// Start listening; `None` when the handler cannot be installed.
    fn new() -> Option<Self> {
        #[cfg(unix)]
        let signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
        #[cfg(windows)]
        let signal = tokio::signal::windows::ctrl_c();
        match signal {
            Ok(signal) => Some(Self { signal }),
            Err(error) => {
                tracing::debug!("cannot listen for Ctrl-C: {error}");
                None
            }
        }
    }

    /// Wait for the next Ctrl-C: `true` when it came, `false` when the
    /// stream ended (the runtime is shutting down).
    async fn recv(&mut self) -> bool {
        self.signal.recv().await.is_some()
    }
}
