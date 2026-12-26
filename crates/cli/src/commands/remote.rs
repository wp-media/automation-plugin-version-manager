//! Connecting to the inventory's servers and sites (plan P4.3): `apvm
//! server test`, `apvm site test`, and the test `server add` / `site add`
//! run before saving.
//!
//! - [`Remote`]: what a command asks of a server or site (a server's
//!   login check, a site's full read-only probe), injected so whole
//!   commands run in unit tests without SSH. [`SshRemote`] is the real
//!   one: system OpenSSH through `apvm-sites`, one transport per server
//!   (shared connections in `~/.apvm/ssh-mux`, at most
//!   [`ServerLimits::DEFAULT_PER_SERVER`] calls per server at once).
//! - [`check`]: what a test found, as the CLI shows it ([`ServerCheck`],
//!   [`SiteCheck`]), with the host keys ssh trusted on the way.
//! - [`remedy`]: what the user can do about a failure, by code and by the
//!   line ssh printed (plan §3.5 "Classification table").
//! - [`render`]: the reports, as text and as `--json` documents.
//!
//! Tests run concurrently through the library's
//! [`fan_out`](apvm_sites::ops::runner::fan_out): at most `jobs` at a time,
//! results in the order asked.
//!
//! Nothing here changes a server: the server check runs `id` and
//! `command -v` as the login user, the site probe is read-only (plan
//! §6.2).

pub mod check;
mod notices;
pub mod remedy;
pub mod render;
#[cfg(test)]
pub(crate) mod tests;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_sites::remote::{HostKeyPolicy, ServerLimits, SshOptions, SshTransport};
use apvm_sites::wp::probe::probe_server;
use apvm_sites::{EntityKind, INVENTORY_VERSION, Inventory, ResolvedServer, ResolvedSite, Session};

use super::inventory::{Console, Failure, HINT, count};
use super::site::unlock::{ManagerLocks, SiteLocks};
use crate::prompt;

pub use check::{ServerCheck, SiteCheck};
use notices::Noticing;

/// How long a server's test may run once connected: it runs `id` and
/// `command -v` only. The connection's own time is added on top
/// ([`server_test_timeout`]).
pub const SERVER_TEST_TIMEOUT: Duration = Duration::from_secs(60);

/// How many tests run at once unless `-j` says otherwise (plan §5.1).
pub use apvm_sites::ops::runner::DEFAULT_JOBS;

/// A future a [`Remote`] returns: it may borrow the remote and its
/// arguments, and need not be `Send` (the CLI runs on one thread).
pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// What the commands that connect ask of the servers.
pub trait Remote {
    /// Connect to `server` and read its login user and tools.
    ///
    /// # Arguments
    ///
    /// * `server` - The server, with its effective SSH settings
    /// * `keys` - What ssh does with an unknown host key
    fn test_server<'a>(
        &'a self,
        server: &'a ResolvedServer,
        keys: HostKeyPolicy,
    ) -> LocalFuture<'a, ServerCheck>;

    /// Probe `site` (read-only, plan §6.2).
    ///
    /// # Arguments
    ///
    /// * `site` - The site, with its effective settings
    /// * `keys` - What ssh does with an unknown host key
    fn test_site<'a>(
        &'a self,
        site: &'a ResolvedSite,
        keys: HostKeyPolicy,
    ) -> LocalFuture<'a, SiteCheck>;

    /// What reads and removes `inventory`'s site locks (`apvm site
    /// unlock`, plan §6.13).
    ///
    /// # Arguments
    ///
    /// * `inventory` - The inventory
    ///
    /// # Errors
    ///
    /// Why no reader can be made (not expected).
    fn site_locks(&self, inventory: Inventory) -> Result<Box<dyn SiteLocks>, Failure>;
}

/// The real [`Remote`]: system OpenSSH, through `apvm-sites`.
pub struct SshRemote {
    /// Where shared connections' sockets go (`~/.apvm/ssh-mux`).
    control_dir: PathBuf,
    /// The calls each server may run at once, shared by every transport.
    limits: ServerLimits,
    /// One transport per server and host key policy, so the sites of a
    /// server share its connection and its `ssh -G` answers.
    transports: Mutex<HashMap<(String, bool), Arc<SshTransport>>>,
}

impl SshRemote {
    /// A remote whose shared connections live in `control_dir` (or, when
    /// that path is too long for a socket, `/tmp/apvm-mux-<uid>`).
    ///
    /// # Arguments
    ///
    /// * `control_dir` - The control directory (`~/.apvm/ssh-mux`)
    pub fn new(control_dir: PathBuf) -> Self {
        Self {
            control_dir,
            limits: ServerLimits::default(),
            transports: Mutex::new(HashMap::new()),
        }
    }

    /// The transport to `server` for `keys`, made once (`apvm wp` commands
    /// share it among the server's sites).
    ///
    /// # Arguments
    ///
    /// * `server` - The server
    /// * `keys` - What ssh does with an unknown host key
    pub fn transport(&self, server: &ResolvedServer, keys: HostKeyPolicy) -> Arc<SshTransport> {
        let key = (server.id.clone(), keys == HostKeyPolicy::AcceptNew);
        // A poisoned lock only means another test panicked while holding
        // it; the map itself is still whole.
        let mut transports = self
            .transports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let transport = transports.entry(key).or_insert_with(|| {
            let options = SshOptions::new()
                .with_host_keys(keys)
                .with_control_dir(&self.control_dir)
                .with_tmp_control_fallback()
                .with_server_limits(self.limits.clone());
            Arc::new(SshTransport::new(server.clone(), options))
        });
        Arc::clone(transport)
    }
}

impl Remote for SshRemote {
    fn test_server<'a>(
        &'a self,
        server: &'a ResolvedServer,
        keys: HostKeyPolicy,
    ) -> LocalFuture<'a, ServerCheck> {
        Box::pin(async move {
            let transport = self.transport(server, keys);
            let noticing = Noticing::new(transport.as_ref());
            let outcome = probe_server(&noticing, server_test_timeout(server)).await;
            ServerCheck {
                host_keys: noticing.notices(),
                outcome: outcome.map(|facts| check::Login::of(&facts)),
            }
        })
    }

    fn test_site<'a>(
        &'a self,
        site: &'a ResolvedSite,
        keys: HostKeyPolicy,
    ) -> LocalFuture<'a, SiteCheck> {
        Box::pin(async move {
            let transport = self.transport(&site.server, keys);
            let noticing = Noticing::new(transport.as_ref());
            let outcome = Session::open(&noticing, site)
                .await
                .map(|session| check::SiteSummary::of(session.probe()));
            SiteCheck {
                host_keys: noticing.notices(),
                outcome,
            }
        })
    }

    fn site_locks(&self, inventory: Inventory) -> Result<Box<dyn SiteLocks>, Failure> {
        let ssh = SshOptions::new()
            .with_control_dir(&self.control_dir)
            .with_tmp_control_fallback();
        Ok(Box::new(ManagerLocks::new(inventory, ssh)?))
    }
}

/// The whole time a server's test may take: [`SERVER_TEST_TIMEOUT`] plus
/// the connect timeout of the server and of each jump host. A call that
/// does not share a connection (jump hosts, `--no-multiplex`, Windows)
/// connects inside its own timeout, so a slow but allowed connection must
/// end as ssh's `ssh_timeout`, not as the test's `timeout`.
///
/// # Arguments
///
/// * `server` - The server, with its effective SSH settings
pub fn server_test_timeout(server: &ResolvedServer) -> Duration {
    let hops = server
        .ssh
        .proxy_jump
        .as_ref()
        .map_or(0, |jump| jump.value.split(',').count());
    let connect = u64::from(server.ssh.connect_timeout_secs.value);
    let connects = u64::try_from(hops + 1).unwrap_or(u64::MAX);
    SERVER_TEST_TIMEOUT.saturating_add(Duration::from_secs(connect.saturating_mul(connects)))
}

/// The host key policy `--trust-new-host-key` asks for.
///
/// # Arguments
///
/// * `trust_new` - Whether the flag was passed
pub fn host_keys(trust_new: bool) -> HostKeyPolicy {
    if trust_new {
        HostKeyPolicy::AcceptNew
    } else {
        HostKeyPolicy::Strict
    }
}

/// `inventory`, when this apvm may change it: an `add` refuses a
/// read-only (newer) inventory before it connects anywhere, as saving
/// would.
///
/// # Arguments
///
/// * `inventory` - The inventory as loaded
///
/// # Errors
///
/// The library's `inventory_read_only` refusal.
pub fn writable(inventory: Inventory) -> Result<Inventory, Failure> {
    if !inventory.is_read_only() {
        return Ok(inventory);
    }
    Err(Failure::Sites(apvm_sites::Error::InventoryReadOnly {
        found: inventory.version(),
        supported: INVENTORY_VERSION,
    }))
}

/// What to do about a record `add` did not save.
const NOT_ADDED_HINT: &str =
    "fix the problem and add it again, or pass --no-test to save it without testing";

/// After `add` tested a new record: go on when the test passed; when it
/// failed (`failed`), ask whether to save the record anyway. A yes is warned
/// about at once, but it is a notice of the `--json` document only when the
/// record is really saved, which [`save_tested`] knows.
///
/// # Arguments
///
/// * `console` - Where to ask
/// * `failed` - Why the test failed, if it did
/// * `kind` - What is being added
/// * `id` - Its id
///
/// # Returns
///
/// The warning, when the record is to be saved although its test failed.
///
/// # Errors
///
/// [`Failure::TestFailed`] (with the test's code) when the answer is no,
/// or when there is no terminal to ask on (stdin or, with `--json`,
/// stderr); [`Failure::Prompt`] when the prompt fails.
fn save_anyway(
    console: &mut Console<'_>,
    failed: Option<&apvm_sites::Error>,
    kind: EntityKind,
    id: &str,
) -> Result<Option<String>, Failure> {
    let Some(error) = failed else {
        return Ok(None);
    };
    let code = error.code().as_str();
    let question = format!("The test failed ({code}). Save {kind} '{id}' anyway? [y/N]");
    let why = match (console.ask)(&question) {
        Ok(Some(true)) => {
            let warning = format!("saving {kind} '{id}' although its test failed ({code})");
            console.warn(&warning);
            return Ok(Some(warning));
        }
        Ok(Some(false)) => "",
        Ok(None) => ", and stdin is not a terminal to ask whether to save it anyway",
        Err(error) if prompt::is_unseen(&error) => {
            ", and stderr is not a terminal to ask whether to save it anyway"
        }
        Err(error) => return Err(Failure::Prompt(error)),
    };
    console.note_once(HINT, NOT_ADDED_HINT);
    Err(Failure::TestFailed {
        message: format!(
            "{kind} '{id}' was not added: its test failed ({code}){why}\n  {NOT_ADDED_HINT}"
        ),
        code,
    })
}

/// The test `add` ran on a record it has not saved yet, as it is told.
pub struct TestReport<'a> {
    /// What is being added.
    pub kind: EntityKind,
    /// Its id.
    pub id: &'a str,
    /// Why the test failed, if it did.
    pub failed: Option<&'a apvm_sites::Error>,
    /// The report for people.
    pub text: String,
    /// The advice in `text` that a `--json` test has no field for.
    pub hints: Vec<String>,
    /// The new host keys ssh trusted, a sentence each. A `--json` test has
    /// them, an `error` document has no test.
    pub trusted: Vec<String>,
}

/// Tell what the test of a new record found, ask whether to save it when it
/// failed, and save it: what `server add` and `site add` do after a test.
///
/// With `json`, each way it ends leaves its one document right:
///
/// - `Ok`: the caller prints it. A record saved although its test failed is
///   a `saved_untested` notice.
/// - [`Failure::TestFailed`] (not saved): `not_added` is printed.
/// - Any other `Err` (the question or the save failed): none is printed. The
///   host keys ssh trusted, which stay on this machine, are `host_key_trusted`
///   notices of the `error` document that follows.
///
/// # Arguments
///
/// * `report` - The test
/// * `json` - `--json`
/// * `console` - Where the report, the question and the document go
/// * `not_added` - Makes the document of a record that is not saved
/// * `save` - Saves the record
///
/// # Returns
///
/// What `save` returned.
///
/// # Errors
///
/// Those of [`save_anyway`], `save` and `not_added`.
pub fn save_tested<T>(
    report: &TestReport<'_>,
    json: bool,
    console: &mut Console<'_>,
    not_added: impl FnOnce() -> Result<String, Failure>,
    save: impl FnOnce() -> Result<T, Failure>,
) -> Result<T, Failure> {
    let result = accept(report, json, console).and_then(|untested| {
        let saved = save()?;
        if let Some(warning) = untested {
            console.note("saved_untested", &warning);
        }
        Ok(saved)
    });
    match &result {
        Err(Failure::TestFailed { .. }) if json => console.show(&not_added()?, true),
        Err(_) if json => tell_trusted(report, console),
        _ => {}
    }
    result
}

/// Tell the test and ask whether to save the record ([`save_anyway`]). With
/// `json` the document holds the report, and stderr shows it right before
/// the question only (without a terminal, before the refusal), as `apvm wp`
/// does with its plan.
///
/// # Arguments
///
/// * `report` - The test
/// * `json` - `--json`
/// * `console` - Where the report and the question go
///
/// # Errors
///
/// Those of [`save_anyway`].
fn accept(
    report: &TestReport<'_>,
    json: bool,
    console: &mut Console<'_>,
) -> Result<Option<String>, Failure> {
    if json {
        for hint in &report.hints {
            console.note_once(HINT, hint);
        }
        if report.failed.is_some() {
            (console.err)(&report.text);
        }
    } else {
        console.print(&report.text);
    }
    save_anyway(console, report.failed, report.kind, report.id)
}

/// Add the host keys ssh trusted to the notices, on stderr too unless the
/// report of a failed test showed them there ([`accept`]).
///
/// # Arguments
///
/// * `report` - The test
/// * `console` - Where the notices go
fn tell_trusted(report: &TestReport<'_>, console: &mut Console<'_>) {
    for sentence in &report.trusted {
        if report.failed.is_none() {
            console.warn(sentence);
        }
        console.note("host_key_trusted", sentence);
    }
}

/// [`Failure::TestFailed`] when any test failed: `<kind> '<id>' failed its
/// test (<code>)` for a single test, `N of M <kind>s failed the test` for
/// several, with the first failure's code (plan §4.5).
///
/// # Arguments
///
/// * `kind` - What was tested
/// * `failures` - The id and error of each failed test, in report order
/// * `total` - How many tests ran
///
/// # Errors
///
/// [`Failure::TestFailed`] when `failures` is not empty.
pub fn failed_tests(
    kind: EntityKind,
    failures: &[(&str, &apvm_sites::Error)],
    total: usize,
) -> Result<(), Failure> {
    let Some((id, error)) = failures.first() else {
        return Ok(());
    };
    let code = error.code().as_str();
    let message = if total == 1 {
        format!("{kind} '{id}' failed its test ({code})")
    } else {
        format!(
            "{} of {} failed the test",
            failures.len(),
            count(total, kind.as_str())
        )
    };
    Err(Failure::TestFailed { message, code })
}
