//! The remote guard of every stdin script: what ends the server side of a
//! call that apvm stopped waiting for (plan §6.1 item 7, revision 20
//! follow-up).
//!
//! Killing the local `ssh` (a timeout, a dropped future, napi's
//! `process.exit()`) closes the session's channel, but sshd signals
//! nothing in a session without a pseudo-terminal: `sh -s` and what it
//! started (`sudo … wp …`, a `grep` stuck on a FIFO) kept running, one more
//! per call (verified on the harness, direct and multiplexed). Two
//! background watchers, started by the script before its commands, end
//! them instead:
//!
//! - **Channel closed:** the client keeps stdin open after the script
//!   until the call's output ends, so `cat` on a copy of stdin (fd 3) sees
//!   EOF exactly when the channel closes (the local ssh died, or the
//!   connection dropped).
//! - **Deadline:** `sleep <secs>` for a connection that died silently
//!   (the channel never closes). The deadline is the call's timeout plus
//!   [`DEADLINE_MARGIN_SECS`], counted from the script's start, so it
//!   always passes after the local timeout: a live call is always ended
//!   (and reported) by the local side, never by its own server.
//!
//! The watcher that fires sends `SIGTERM` to the script's process group
//! (`kill -TERM 0`): the login user's processes, and `sudo`, which relays
//! it to the command it runs as the identity (root and `runuser` reach
//! every process). After [`KILL_GRACE_SECS`] it sends `SIGKILL` to what is
//! left of the group (the watcher itself last). When the commands end, the
//! epilogue ([`STOP`]) stops both watchers, which `SIGKILL` their own
//! `cat` and `sleep` first, so a finished call leaves nothing behind.
//!
//! A watcher fires only when its `cat` or `sleep` ended with status 0
//! (EOF, the deadline): a login `PATH` without them leaves the script
//! unguarded rather than killed at once.
//!
//! Only POSIX `sh` features (`trap`, `wait`, `kill 0`, `$!`, `exec 3<&0`),
//! `cat` and `sleep`; verified with dash, bash 5.2 and 3.2 as `sh`, zsh,
//! ksh and busybox ash, behind bash, dash, zsh, fish and tcsh login
//! shells, `sudo -n` (`use_pty` set, no terminal), `runuser`, and a
//! multiplexed connection. Uploads carry no guard: stdin is their payload,
//! and their `tee` ends at the EOF a closed channel gives.

use std::time::Duration;

/// Seconds the deadline runs past the call's timeout, so the local
/// timeout always comes first (the remote script starts after the local
/// clock).
pub(crate) const DEADLINE_MARGIN_SECS: u64 = 5;
/// Seconds between a watcher's `SIGTERM` and its `SIGKILL`.
pub(crate) const KILL_GRACE_SECS: u64 = 5;
/// A watcher's redirections: it reads and writes nothing of the call's.
const QUIET: &str = "</dev/null >/dev/null 2>&1";
/// The epilogue part that stops both watchers once the commands ended.
pub(crate) const STOP: &str = r#"kill "$apvm_w" "$apvm_t" 2>/dev/null"#;

/// When the server ends a script on its own: whole seconds after the
/// script started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RemoteDeadline(u64);

impl RemoteDeadline {
    /// The deadline of a call that may run `timeout`: `timeout` rounded up
    /// to whole seconds, plus a 5 s margin (saturating), so the local
    /// timeout always comes first.
    ///
    /// # Arguments
    ///
    /// * `timeout` - The call's local timeout
    pub fn for_timeout(timeout: Duration) -> Self {
        let whole = timeout.as_secs();
        let secs = if timeout.subsec_nanos() > 0 {
            whole.saturating_add(1)
        } else {
            whole
        };
        Self(secs.saturating_add(DEADLINE_MARGIN_SECS))
    }

    /// The deadline in seconds.
    pub fn secs(self) -> u64 {
        self.0
    }
}

/// What a watcher does once it fires: ignore `SIGTERM` itself, send it to
/// the group, wait the grace, then `SIGKILL` the group.
fn end_group() -> String {
    format!("{{ trap '' TERM; kill -TERM 0; sleep {KILL_GRACE_SECS}; kill -KILL 0; }}")
}

/// The two lines that start the watchers (`apvm_w`: channel closed,
/// `apvm_t`: deadline), for a script laid out in lines.
///
/// Each watcher is a subshell whose `SIGTERM` trap (the epilogue's
/// [`STOP`]) kills its own `cat` or `sleep` before it exits, and whose
/// stdin, stdout and stderr are `/dev/null`, so sshd never waits for it.
/// The trap sends `SIGKILL`: a `SIGTERM` reaching the child between its
/// fork and its exec runs the trap handler it inherited, which drops the
/// signal, and the `sleep` then outlived the call (dash and busybox ash,
/// verified). The first watcher reads the script's stdin through fd 3, a
/// copy `exec 3<&0` makes (an asynchronous list's stdin is `/dev/null`,
/// whatever it redirects, in dash and ksh). fd 3 stays open to the end,
/// and the commands inherit it unless sudo closes it (its default
/// `closefrom`); nothing more is ever written to it. bash 3.2 (macOS's
/// `/bin/sh`) reads its script through it then: any redirection of fd 3
/// (`exec 3<&-`, a command's own `3<&-` or `3</dev/null`, a subshell's
/// `exec 3<&-`; with the copy on fd 9 too) made it abort (`SIGABRT`) a command of
/// 100 words or more (verified).
///
/// # Arguments
///
/// * `deadline` - When the deadline watcher fires
pub(crate) fn start(deadline: RemoteDeadline) -> String {
    let end = end_group();
    let stop_child = r#"trap 'kill -KILL "$!"; exit 0' TERM"#;
    format!(
        "exec 3<&0; ({stop_child}; cat <&3 & wait \"$!\" && {end}) {QUIET} & apvm_w=$!\n\
         ({stop_child}; sleep {secs} & wait \"$!\" && {end}) {QUIET} & apvm_t=$!",
        secs = deadline.secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_round_up_and_add_the_margin() {
        let cases = [
            (Duration::ZERO, 5),
            (Duration::from_millis(1), 6),
            (Duration::from_secs(4), 9),
            (Duration::from_millis(4_001), 10),
            (Duration::from_secs(300), 305),
            (Duration::from_secs(86_400), 86_405),
            (Duration::MAX, u64::MAX),
        ];
        for (timeout, secs) in cases {
            assert_eq!(
                RemoteDeadline::for_timeout(timeout).secs(),
                secs,
                "{timeout:?}"
            );
        }
    }

    #[test]
    fn the_watchers_golden() {
        assert_eq!(
            start(RemoteDeadline::for_timeout(Duration::from_secs(300))),
            "exec 3<&0; (trap 'kill -KILL \"$!\"; exit 0' TERM; cat <&3 & wait \"$!\" && \
             { trap '' TERM; kill -TERM 0; sleep 5; kill -KILL 0; }) </dev/null >/dev/null 2>&1 & apvm_w=$!\n\
             (trap 'kill -KILL \"$!\"; exit 0' TERM; sleep 305 & wait \"$!\" && \
             { trap '' TERM; kill -TERM 0; sleep 5; kill -KILL 0; }) </dev/null >/dev/null 2>&1 & apvm_t=$!"
        );
        assert_eq!(STOP, "kill \"$apvm_w\" \"$apvm_t\" 2>/dev/null");
    }

    #[test]
    fn only_the_deadlines_digits_vary() {
        let short = start(RemoteDeadline::for_timeout(Duration::ZERO));
        let long = start(RemoteDeadline::for_timeout(Duration::from_secs(86_400)));
        assert_eq!(short.replace("sleep 5 &", "sleep 86405 &"), long);
        assert_eq!(long.lines().count(), 2);
    }
}
