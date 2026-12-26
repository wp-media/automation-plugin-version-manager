//! Cancelling a call from JavaScript with an `AbortSignal`.
//!
//! ```text
//! AbortWatch::start(signal)   listener added, on the JS thread
//!   → the call runs until the channel says `true` (CallGuard::run_until)
//!   → AbortWatch::end()       listener removed, before the promise settles
//! ```
//!
//! The listener is added with `addEventListener`: napi-rs's own `AbortSignal`
//! type sets `signal.onabort`, which would replace the caller's handler.
//!
//! The signal is the caller's object, so touching it may run the caller's
//! code (a getter, a patched method). That happens here only, on the JS
//! thread, and what it throws never outlives the call.
//!
//! A listener before ours that calls `stopImmediatePropagation()` hides the
//! abort from us, as from every later listener.

use napi::Env;
use napi::bindgen_prelude::{FnArgs, Function, FunctionRef, Object};
use tokio::sync::watch;

use crate::error::clear_pending_exception;

/// JavaScript that calls `abort` when `signal` aborts (at once when it
/// already did: its event never fires again), and returns a function that
/// removes the listener; `null` when `signal` is not an `AbortSignal`.
///
/// Judged by its members, not by `instanceof`: a signal of another realm or
/// a polyfill works too.
const WATCHER: &str = r#"(function watchApvmAbort(signal, abort) {
  'use strict';
  const aborted = signal.aborted;
  if (
    typeof aborted !== 'boolean' ||
    typeof signal.addEventListener !== 'function' ||
    typeof signal.removeEventListener !== 'function'
  ) {
    return null;
  }
  if (aborted) {
    abort();
    return () => {};
  }
  const remove = () => { signal.removeEventListener('abort', abort); };
  try {
    signal.addEventListener('abort', abort, { once: true });
    // It may have aborted while it was read above: no event tells.
    if (signal.aborted) abort();
  } catch (error) {
    try { remove(); } catch {}
    throw error;
  }
  return remove;
})"#;

/// Why a `signal` that is an object, but not an `AbortSignal`, is refused.
const NOT_A_SIGNAL: &str = "`signal` must be an AbortSignal";

/// The arguments of [`WATCHER`]: the signal, and what to call on its abort.
type WatcherArgs<'a> = FnArgs<(&'a Object<'a>, Function<'a, (), ()>)>;

/// One call's listener on its caller's signal.
///
/// Dropping it frees the references only: [`Self::end`] removes the listener,
/// which takes the JS thread.
pub(crate) struct AbortWatch {
    /// Becomes `true` when the signal aborts, for good.
    aborted: watch::Receiver<bool>,
    /// Removes the listener. It holds the signal too, so a signal nothing
    /// else refers to can still abort the call.
    remove: FunctionRef<(), ()>,
}

impl AbortWatch {
    /// Listen for the abort of `signal`.
    ///
    /// # Arguments
    ///
    /// * `env` - The calling env
    /// * `signal` - The caller's `signal`: any object
    ///
    /// # Errors
    ///
    /// A message when it is not an `AbortSignal`, or when it or the script
    /// failed; what the signal threw is then left pending in `env`.
    pub(crate) fn start(env: &Env, signal: &Object<'_>) -> Result<Self, String> {
        Self::listen(env, signal)
            .map_err(|error| format!("`signal` could not be read: {error}"))?
            .ok_or_else(|| NOT_A_SIGNAL.to_string())
    }

    /// Run [`WATCHER`] on `signal`.
    ///
    /// # Arguments
    ///
    /// As [`Self::start`]'s.
    ///
    /// # Returns
    ///
    /// `None` when it is not an `AbortSignal`.
    ///
    /// # Errors
    ///
    /// When a JS value cannot be created or the script throws (left pending:
    /// `apply`, unlike `call`, does not take it).
    fn listen(env: &Env, signal: &Object<'_>) -> napi::Result<Option<Self>> {
        let watcher: Function<'_, WatcherArgs<'_>, Option<Function<'_, (), ()>>> =
            env.run_script(WATCHER)?;
        let sender = watch::Sender::new(false);
        let aborted = sender.subscribe();
        let abort = env.create_function_from_closure("apvmAbort", move |_| {
            sender.send_replace(true);
            Ok(())
        })?;
        let Some(remove) = watcher.apply((), (signal, abort).into())? else {
            return Ok(None);
        };
        let reference = remove.create_ref();
        if reference.is_err() {
            // Nothing could remove the listener later.
            remove.apply((), ())?;
        }
        Ok(Some(Self {
            aborted,
            remove: reference?,
        }))
    }

    /// The channel that becomes `true` when the signal aborts.
    pub(crate) fn receiver(&self) -> watch::Receiver<bool> {
        self.aborted.clone()
    }

    /// Stop listening. Whatever the signal throws is discarded: it must not
    /// replace the call's outcome.
    ///
    /// # Arguments
    ///
    /// * `env` - The env that made the call, on its JS thread
    ///
    /// # Returns
    ///
    /// Whether the signal has aborted.
    pub(crate) fn end(&self, env: &Env) -> bool {
        let removed = self
            .remove
            .borrow_back(env)
            .and_then(|remove| remove.apply((), ()));
        if removed.is_err() {
            clear_pending_exception(env);
        }
        *self.aborted.borrow()
    }
}
