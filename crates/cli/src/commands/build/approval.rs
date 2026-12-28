//! `apvm build`'s trust prompt: code that does not come from the plugin's
//! registry repository (a fork PR, a `--repo` clone or a `--from-repo`
//! repository the core does not trust) is built only once the user
//! approved its exact commit, or passed `--trust-fork` (plan §3.1, §4.1,
//! D9–D11; build-sources S8).
//!
//! The flow ([`run_approved`]): run with [`ForkApproval::Deny`]; on
//! [`Error::ForkNotApproved`], [`Error::LocalRepoNotTrusted`] or
//! [`Error::SourceRepoNotTrusted`] ask (only on a terminal, default No)
//! and, on yes, run again with [`ForkApproval::Commit`] of the commit
//! shown. The core gate does the checking, so a push (or a moved local
//! `HEAD`) between the question and the retry fails
//! ([`Error::ForkApprovalStale`], [`Error::LocalApprovalStale`],
//! [`Error::SourceRepoApprovalStale`]: refused, never asked again) instead
//! of building unapproved code. One yes covers a fork PR inside a
//! `--from-repo` repository too: both core gates check the same commit.
//! Approvals are never stored: every run asks again.

mod local;
mod source_repo;

use std::fmt;
use std::future::Future;
use std::io::{self, IsTerminal};

use apvm_core::projects::Project;
use apvm_core::{Advisor, Error, ForkApproval};
use apvm_sites::printable;

use super::advice::{CONTAINER_ADVICE, on_refusal, private_libraries};
use super::container::advice;
use super::json::BuildNotes;
use crate::color::{self, Color};
use crate::prompt;

/// Asks a yes/no question: `None` when nobody can be asked (stdin is not a
/// terminal), else whether the answer is yes (the shape of the inventory
/// commands' `Console::ask`). Injected so tests can script the answer.
pub type Ask<'a> = &'a mut dyn FnMut(&str) -> io::Result<Option<bool>>;

/// Why `apvm build` failed.
#[derive(Debug)]
pub enum BuildFailure {
    /// An `apvm-core` error, shown as is.
    Core(Error),
    /// Untrusted code was not built: declined, not askable (no terminal),
    /// not bindable to a commit, or changed since approved. The message
    /// says what to do.
    NotApproved(String),
    /// Either of them, where a container is recommended
    /// ([`super::advice::on_refusal`]).
    Advised {
        /// Why it failed.
        failure: Box<BuildFailure>,
        /// The advice, a line after the message.
        advice: String,
    },
}

impl BuildFailure {
    /// This failure with `advice` after its message, if there is some.
    ///
    /// # Arguments
    ///
    /// * `advice` - From [`super::advice::on_refusal`]
    fn advised(self, advice: Option<&str>) -> Self {
        match advice {
            Some(advice) => Self::Advised {
                failure: Box::new(self),
                advice: advice.to_string(),
            },
            None => self,
        }
    }
}

impl fmt::Display for BuildFailure {
    /// The core error's message, or the refusal's. A build stopped at a time
    /// limit also says how to raise it ([`limit_option`]), and one of trusted
    /// code that could not run in a container how to do without, or with which
    /// setting ([`advice`]); installs show the core error itself and
    /// [`raise_advice`] beside it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(error) => {
                error.fmt(f)?;
                if let Some(option) = limit_option(error, &BUILD_LIMITS) {
                    write!(f, " (raise it with {option} <SECS>)")?;
                }
                advice(error)
                    .iter()
                    .try_for_each(|line| write!(f, "\n{line}"))
            }
            Self::NotApproved(message) => f.write_str(message),
            Self::Advised { failure, advice } => write!(f, "{failure}\n{advice}"),
        }
    }
}

/// The options that set a command's build time limits.
#[derive(Debug)]
pub struct LimitOptions {
    /// The whole build's.
    build: &'static str,
    /// Each step's.
    step: &'static str,
}

/// The options of `apvm build`.
pub const BUILD_LIMITS: LimitOptions = LimitOptions {
    build: "--timeout",
    step: "--step-timeout",
};

/// The options of `apvm wp install`.
pub const INSTALL_LIMITS: LimitOptions = LimitOptions {
    build: "--build-timeout",
    step: "--build-step-timeout",
};

/// The option that raises the time limit `error` reached.
///
/// # Arguments
///
/// * `error` - Why the build failed
/// * `options` - The options of the command that ran it
///
/// # Returns
///
/// The step's option for a step's limit, else the whole build's; `None` for
/// any other error, and for a limit that cannot be raised.
fn limit_option(error: &Error, options: &LimitOptions) -> Option<&'static str> {
    let Error::BuildTimedOut { limit, step } = error else {
        return None;
    };
    if limit.as_secs() >= super::MAX_LIMIT_SECS {
        return None;
    }
    Some(match step {
        Some(_) => options.step,
        None => options.build,
    })
}

/// How to raise the time limit `error` reached, as a line of advice.
///
/// # Arguments
///
/// * `error` - Why the build failed
/// * `options` - The options of the command that ran it
///
/// # Returns
///
/// The line, without its line end; `None` where no option helps
/// ([`limit_option`]).
pub fn raise_advice(error: &Error, options: &LimitOptions) -> Option<String> {
    let option = limit_option(error, options)?;
    Some(format!("advice: raise the limit with {option} <SECS>"))
}

impl std::error::Error for BuildFailure {
    /// The core error's own cause (as if it were returned directly).
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Core(error) => error.source(),
            Self::NotApproved(_) => None,
            Self::Advised { failure, .. } => failure.source(),
        }
    }
}

impl From<Error> for BuildFailure {
    /// Wrap an `apvm-core` error.
    fn from(error: Error) -> Self {
        Self::Core(error)
    }
}

/// Ask `question` only if the user can see it: the question goes to stderr,
/// so with stderr redirected (a log file, CI) nothing is asked and the build
/// is refused like without a terminal on stdin (`None`). In text mode the
/// other commands' prompts check stdin only (`prompt::confirm_on_terminal`);
/// this one guards running untrusted code, so it never asks blind, whatever
/// the output.
///
/// # Arguments
///
/// * `stderr_is_terminal` - Whether stderr is a terminal
/// * `question` - The question
/// * `ask` - Asks it (checking stdin itself)
///
/// # Errors
///
/// Those of `ask`.
pub fn ask_if_visible(
    stderr_is_terminal: bool,
    question: &str,
    ask: impl FnOnce(&str) -> io::Result<Option<bool>>,
) -> io::Result<Option<bool>> {
    if !stderr_is_terminal {
        return Ok(None);
    }
    ask(question)
}

/// The production [`Ask`] of `apvm build` and `apvm wp install`: the
/// question, in yellow, on stderr, answered on stdin; `None` (nothing
/// asked) unless stdin and stderr are both terminals ([`ask_if_visible`],
/// [`prompt::confirm_on_terminal`]), so it never blocks a script or a
/// pipe.
///
/// # Arguments
///
/// * `question` - The question
///
/// # Errors
///
/// Writing the question or reading the answer failed.
pub fn ask_on_terminal(question: &str) -> io::Result<Option<bool>> {
    ask_fresh(
        io::stderr().is_terminal(),
        question,
        discard_typed_ahead,
        |question| prompt::confirm_on_terminal(&color::paint_stderr(question, Color::Yellow)),
    )
}

/// Ask a code-trust question only on fresh input: when it is visible
/// ([`ask_if_visible`]), `flush` discards what was typed before it is
/// shown, then `ask` asks it. A line typed ahead (a `y⏎` meant for the
/// plan's question, keys pressed while the reference resolved) could
/// otherwise approve code its user never saw named. Nothing is flushed
/// when nothing is asked.
///
/// # Arguments
///
/// * `stderr_is_terminal` - Whether stderr is a terminal
/// * `question` - The question
/// * `flush` - Discards pending input (best effort: it cannot fail)
/// * `ask` - Asks it (checking stdin itself)
///
/// # Errors
///
/// Those of `ask`.
fn ask_fresh(
    stderr_is_terminal: bool,
    question: &str,
    flush: impl FnOnce(),
    ask: impl FnOnce(&str) -> io::Result<Option<bool>>,
) -> io::Result<Option<bool>> {
    ask_if_visible(stderr_is_terminal, question, |question| {
        flush();
        ask(question)
    })
}

/// Discard input typed on the terminal but not read yet (Unix: `tcflush`
/// of stdin's input queue), only when stdin is a terminal. Best effort:
/// a failure is ignored, as the question is asked anyway and only `y` or
/// `yes` typed after it approves. Elsewhere a no-op (no portable way;
/// the question then reads what was typed ahead, as other prompts do).
fn discard_typed_ahead() {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return;
    }
    #[cfg(unix)]
    {
        use rustix::termios::{QueueSelector, tcflush};
        // Repeated, as macOS interrupts it in a background job, once that is
        // resumed: what was typed after `fg` would then answer the question.
        let _ = rustix::io::retry_on_intr(|| tcflush(&stdin, QueueSelector::IFlush));
    }
}

/// The plugin's registry repository as questions and refusals name it:
/// `owner/repo`.
///
/// # Arguments
///
/// * `project` - The plugin's project
pub fn registry_name(project: &Project) -> String {
    format!("{}/{}", project.owner, project.repo)
}

/// What follows an attempt ([`next_step`]).
#[derive(Debug, PartialEq, Eq)]
enum Step<T> {
    /// Finished: the attempt's output.
    Done(T),
    /// Run again with this approval (the user said yes).
    Retry(ForkApproval),
}

/// What the core refused to build without an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Untrusted {
    /// A fork PR.
    Fork(Fork),
    /// A `--repo` clone.
    Local(local::LocalRefusal),
    /// A `--from-repo` repository: its `owner/repo` (GitHub's canonical
    /// name).
    SourceRepo(String),
}

impl Untrusted {
    /// The question asking to approve `commit` ([`fork_prompt`],
    /// [`local::prompt`], [`source_repo::prompt`]).
    ///
    /// # Arguments
    ///
    /// * `commit` - The commit a yes approves
    /// * `registry` - The plugin's registry repository (`owner/repo`)
    /// * `place` - Where it would be built
    fn prompt(&self, commit: &str, registry: &str, place: Place<'_>) -> String {
        match self {
            Self::Fork(fork) => fork_prompt(fork, commit, registry, place),
            Self::Local(refusal) => local::prompt(refusal, commit, registry, place),
            Self::SourceRepo(repo) => source_repo::prompt(repo, commit, registry, place),
        }
    }

    /// The refusal when the answer is no.
    fn declined(&self) -> String {
        match self {
            Self::Fork(fork) => declined_message(fork.pr),
            Self::Local(refusal) => local::declined_message(refusal),
            Self::SourceRepo(repo) => source_repo::declined_message(repo),
        }
    }

    /// The refusal when nobody can be asked; names `--trust-fork`.
    fn non_interactive(&self, registry: &str) -> String {
        match self {
            Self::Fork(fork) => non_interactive_message(fork.pr),
            Self::Local(refusal) => local::non_interactive_message(refusal, registry),
            Self::SourceRepo(repo) => source_repo::non_interactive_message(repo, registry),
        }
    }
}

/// Where refused code would be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place<'a> {
    /// In a container.
    Container,
    /// On this system, with the advice to use a container, if there is some.
    System(Option<&'a str>),
}

impl<'a> Place<'a> {
    /// The place the core refused.
    ///
    /// # Arguments
    ///
    /// * `in_container` - Whether it is a container
    /// * `advice` - The advice for a build on this system
    fn of(in_container: bool, advice: Option<&'a str>) -> Self {
        match in_container {
            true => Self::Container,
            false => Self::System(advice),
        }
    }
}

/// What a yes to a question means: whose scripts run where, and what they can
/// do there. The three questions share it.
///
/// # Arguments
///
/// * `whose` - Whose scripts: `that fork's`, `that code's`
/// * `registry` - The plugin's registry repository (`owner/repo`)
/// * `place` - Where they would run
///
/// # Returns
///
/// Its lines, but for the first one indented as in the question, without the
/// last one's end.
fn what_runs(whose: &str, registry: &str, place: Place<'_>) -> String {
    let Place::System(advice) = place else {
        let libraries =
            gets_libraries(registry).map_or_else(String::new, |line| format!("\n   {line}"));
        return format!(
            "Building it runs {whose} npm/composer scripts in a container: they cannot read your \
             files,\n   \
             keys or token, but they can reach the internet, your network and services on this \
             machine.\n   \
             The zip holds this code: continue only if you trust it on the sites you install it on.\
             {libraries}"
        );
    };
    // A sentence a line, as the rest of the question has short ones
    let advice = advice.map_or_else(String::new, |advice| {
        format!("\n   {}", advice.replace(". ", ".\n   "))
    });
    format!(
        "Building it runs {whose} npm/composer scripts on this machine, with your\n   \
         permissions (files, SSH keys, tokens). Continue only if you trust this code.{advice}"
    )
}

/// What code of others gets in a container besides itself, if its plugin needs
/// private libraries. The build warns about the same when it starts.
///
/// # Arguments
///
/// * `registry` - The plugin's registry repository (`owner/repo`)
fn gets_libraries(registry: &str) -> Option<String> {
    let libraries = private_libraries(|project| registry_name(project) == registry)?;
    Some(format!("It also gets {libraries}."))
}

/// What a refused fork PR is: the fields of [`Error::ForkNotApproved`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fork {
    /// The PR number.
    pr: u64,
    /// `owner/repo` of the fork, when known.
    head_repo: Option<String>,
    /// `owner:branch` of its head, when known.
    head_label: Option<String>,
}

/// What [`run_approved`] has to know of a build besides how to run it.
#[derive(Clone, Copy)]
pub struct Terms<'a> {
    /// `--trust-fork`: start with [`ForkApproval::Any`], never ask.
    pub trust: bool,
    /// The plugin's registry repository (`owner/repo`).
    pub registry: &'a str,
    /// Whether a container may be recommended when the build is refused. It
    /// changes neither what is asked nor what an answer does.
    pub advisor: &'a Advisor,
    /// Keeps that advice for the document or the run log; `None`: nobody needs
    /// it.
    pub told: Option<&'a BuildNotes>,
}

/// Run `attempt` under the user's approval of untrusted code: the whole
/// prompt/approve/retry flow (see the module docs). At most one retry: a
/// refusal under any approval but [`ForkApproval::Deny`] is final.
///
/// # Arguments
///
/// * `terms` - What to know of it
/// * `ask` - Asks the question ([`Ask`])
/// * `attempt` - Runs the build with an approval; its `bool` is `true` on
///   the first run only (a retry must not repeat what the first one showed)
///
/// # Returns
///
/// The successful attempt's output.
///
/// # Errors
///
/// [`BuildFailure::NotApproved`] when the code was not approved (see
/// [`next_step`]); [`BuildFailure::Core`] for any other error, and when the
/// question cannot be asked or answered (I/O).
pub async fn run_approved<T, F, Fut>(
    terms: Terms<'_>,
    ask: Ask<'_>,
    mut attempt: F,
) -> Result<T, BuildFailure>
where
    F: FnMut(ForkApproval, bool) -> Fut,
    Fut: Future<Output = apvm_core::Result<T>>,
{
    let mut approval = initial_approval(terms.trust);
    let mut first = true;
    loop {
        let result = attempt(approval.clone(), first).await;
        let advice = match &result {
            Err(error) => {
                let is_it = |project: &Project| registry_name(project) == terms.registry;
                on_refusal(error, terms.advisor, is_it).await
            }
            Ok(_) => None,
        };
        if let (Some(told), Some(advice)) = (terms.told, &advice) {
            told.add(CONTAINER_ADVICE, advice);
        }
        match next_step(
            result,
            &approval,
            terms.registry,
            advice.as_deref(),
            &mut *ask,
        )? {
            Step::Done(output) => return Ok(output),
            Step::Retry(next) => {
                approval = next;
                first = false;
            }
        }
    }
}

/// The approval a run starts with: [`ForkApproval::Any`] with
/// `--trust-fork`, else [`ForkApproval::Deny`] (so the core names the
/// commit to approve).
///
/// # Arguments
///
/// * `trust` - Whether `--trust-fork` was passed
pub fn initial_approval(trust: bool) -> ForkApproval {
    if trust {
        ForkApproval::Any
    } else {
        ForkApproval::Deny
    }
}

/// Decide what follows an attempt run under `approval`.
///
/// # Arguments
///
/// * `result` - The attempt's result
/// * `approval` - The approval it ran with
/// * `registry` - The plugin's registry repository (`owner/repo`)
/// * `advice` - To use a container ([`on_refusal`]): in the question, or
///   after a refusal nobody was asked about
/// * `ask` - Asks the question ([`Ask`])
///
/// # Returns
///
/// [`Step::Done`] on success; [`Step::Retry`] with the approved commit when
/// a fork PR, local repository or other repository refused under
/// [`ForkApproval::Deny`] was approved.
///
/// # Errors
///
/// See [`approve`]; a fork PR or other repository without a commit, and
/// [`ForkApprovalStale`](Error::ForkApprovalStale),
/// [`LocalApprovalStale`](Error::LocalApprovalStale),
/// [`SourceRepoApprovalStale`](Error::SourceRepoApprovalStale) or a local
/// refusal under [`ForkApproval::Commit`] (the ref moved), become
/// [`BuildFailure::NotApproved`]; any other error, or a fork or
/// other-repository refusal under an approval, is [`BuildFailure::Core`].
fn next_step<T>(
    result: apvm_core::Result<T>,
    approval: &ForkApproval,
    registry: &str,
    advice: Option<&str>,
    ask: Ask<'_>,
) -> Result<Step<T>, BuildFailure> {
    match result {
        Ok(output) => Ok(Step::Done(output)),
        Err(Error::ForkNotApproved {
            pr,
            head_repo,
            head_label,
            commit,
            in_container,
        }) if *approval == ForkApproval::Deny => {
            let Some(commit) = commit else {
                let refused = BuildFailure::NotApproved(unknown_commit_message(pr));
                return Err(refused.advised(advice));
            };
            let fork = Fork {
                pr,
                head_repo,
                head_label,
            };
            let untrusted = Untrusted::Fork(fork);
            let place = Place::of(in_container, advice);
            approve(&untrusted, commit, registry, place, ask).map(Step::Retry)
        }
        Err(error @ Error::LocalRepoNotTrusted { .. }) => {
            local_step(error, approval, registry, advice, ask).map(Step::Retry)
        }
        Err(Error::SourceRepoNotTrusted {
            repo,
            reference,
            commit,
            in_container,
        }) if *approval == ForkApproval::Deny => {
            let Some(commit) = commit else {
                let message = source_repo::unknown_commit_message(&repo, &reference);
                return Err(BuildFailure::NotApproved(message).advised(advice));
            };
            let untrusted = Untrusted::SourceRepo(repo);
            let place = Place::of(in_container, advice);
            approve(&untrusted, commit, registry, place, ask).map(Step::Retry)
        }
        Err(Error::SourceRepoApprovalStale {
            repo,
            approved,
            current,
        }) => Err(BuildFailure::NotApproved(source_repo::stale_message(
            &repo,
            &approved,
            current.as_deref(),
        ))),
        Err(Error::ForkApprovalStale {
            pr,
            approved,
            current,
        }) => Err(BuildFailure::NotApproved(stale_message(
            pr,
            &approved,
            current.as_deref(),
        ))),
        Err(Error::LocalApprovalStale {
            path,
            approved,
            current,
        }) => Err(BuildFailure::NotApproved(local::stale_message(
            &path, &approved, &current,
        ))),
        // Only for a platform that cannot build the plugin there is some left
        Err(other) => Err(BuildFailure::Core(other).advised(advice)),
    }
}

/// Handle a local repository the core refused under `approval`: under
/// [`ForkApproval::Deny`] ask; under [`ForkApproval::Commit`] the ref now
/// resolves to another commit than the one approved. (The core reports a
/// moved ref itself, as [`Error::LocalApprovalStale`], trusted or not,
/// before this refusal; the arm is a fallback.)
///
/// # Arguments
///
/// * `error` - The core's [`Error::LocalRepoNotTrusted`]
/// * `approval` - The approval the attempt ran with
/// * `registry` - The plugin's registry repository (`owner/repo`)
/// * `advice` - As for [`next_step`]
/// * `ask` - Asks the question ([`Ask`])
///
/// # Returns
///
/// The approval to retry with (see [`approve`]).
///
/// # Errors
///
/// See [`approve`]; [`BuildFailure::NotApproved`] ([`local::stale_message`])
/// under [`ForkApproval::Commit`]; [`BuildFailure::Core`] when `error` is
/// another error, or under [`ForkApproval::Any`].
fn local_step(
    error: Error,
    approval: &ForkApproval,
    registry: &str,
    advice: Option<&str>,
    ask: Ask<'_>,
) -> Result<ForkApproval, BuildFailure> {
    // The core never refuses under `Any`; if it did, asking could loop.
    if *approval == ForkApproval::Any {
        return Err(BuildFailure::Core(error));
    }
    let Error::LocalRepoNotTrusted {
        path,
        origin: _,
        reason,
        commit,
        in_container,
    } = error
    else {
        return Err(BuildFailure::Core(error));
    };
    let refusal = local::LocalRefusal {
        path,
        reason: *reason,
    };
    match approval {
        ForkApproval::Commit(approved) => Err(BuildFailure::NotApproved(local::stale_message(
            &refusal.path,
            approved,
            &commit,
        ))),
        _ => {
            let untrusted = Untrusted::Local(refusal);
            let place = Place::of(in_container, advice);
            approve(&untrusted, commit, registry, place, ask)
        }
    }
}

/// Ask the user to approve `untrusted` at `commit`.
///
/// # Arguments
///
/// * `untrusted` - The refused code
/// * `commit` - The full commit SHA a yes approves
/// * `registry` - The plugin's registry repository (`owner/repo`)
/// * `place` - Where it would be built
/// * `ask` - Asks the question ([`Ask`])
///
/// # Returns
///
/// [`ForkApproval::Commit`] of `commit` when the answer is yes.
///
/// # Errors
///
/// [`BuildFailure::NotApproved`] when nobody can be asked (no terminal) or
/// the answer is no; [`BuildFailure::Core`] ([`Error::Io`]) when the
/// question fails.
fn approve(
    untrusted: &Untrusted,
    commit: String,
    registry: &str,
    place: Place<'_>,
    ask: Ask<'_>,
) -> Result<ForkApproval, BuildFailure> {
    let question = untrusted.prompt(&commit, registry, place);
    match ask(&question).map_err(Error::Io)? {
        Some(true) => Ok(ForkApproval::Commit(commit)),
        Some(false) => Err(BuildFailure::NotApproved(untrusted.declined())),
        None => {
            let refused = BuildFailure::NotApproved(untrusted.non_interactive(registry));
            Err(refused.advised(match place {
                Place::System(advice) => advice,
                Place::Container => None,
            }))
        }
    }
}

/// The question for a fork PR (plan §3.1): where the code comes from, what
/// building it means, the commit approved, then `Build it? [y/N] `.
/// GitHub-controlled text (the fork's repository or label, the commit) is
/// escaped ([`printable`]), so it cannot forge lines or drive the terminal.
///
/// # Arguments
///
/// * `fork` - The refused fork PR
/// * `commit` - The commit a yes approves (shown shortened)
/// * `registry` - The plugin's registry repository (`owner/repo`)
/// * `place` - Where it would be built
fn fork_prompt(fork: &Fork, commit: &str, registry: &str, place: Place<'_>) -> String {
    format!(
        "⚠  PR #{pr} comes from a fork ({origin}), not from {registry}.\n   \
         {runs}\n   \
         Commit: {commit}\n\
         Build it? [y/N] ",
        runs = what_runs("that fork's", registry, place),
        pr = fork.pr,
        origin = fork_origin(fork),
        commit = short(commit),
    )
}

/// Where a fork PR's code lives, escaped: its repository (`owner/repo`),
/// else its head label (`owner:branch`), else that it is unknown (a
/// deleted fork).
///
/// Repository first on purpose, unlike the core errors (label first): the
/// question names whose code runs (plan §3.1), while the `Reference:` line
/// above it already shows the label.
///
/// # Arguments
///
/// * `fork` - The refused fork PR
fn fork_origin(fork: &Fork) -> String {
    fork.head_repo
        .as_deref()
        .or(fork.head_label.as_deref())
        .map_or_else(|| "deleted or unknown repository".to_string(), printable)
}

/// The refusal when stdin is not a terminal (scripts, CI): nobody can
/// approve, so the user must opt in up front.
///
/// # Arguments
///
/// * `pr` - The PR number
fn non_interactive_message(pr: u64) -> String {
    format!("PR #{pr} is from a fork; re-run with --trust-fork to build it")
}

/// The refusal when the user answered anything but yes.
///
/// # Arguments
///
/// * `pr` - The PR number
fn declined_message(pr: u64) -> String {
    format!("PR #{pr} is from a fork and was not approved; nothing was built")
}

/// The refusal for a fork PR whose head commit is unknown: an approval is
/// bound to one commit, so only `--trust-fork` (any commit) can build it.
///
/// # Arguments
///
/// * `pr` - The PR number
fn unknown_commit_message(pr: u64) -> String {
    format!(
        "PR #{pr} is from a fork and its head commit is unknown, so it can't be approved \
         for one commit; re-run with --trust-fork to build it"
    )
}

/// The refusal when the PR moved between the approval and the build.
///
/// # Arguments
///
/// * `pr` - The PR number
/// * `approved` - The commit approved
/// * `current` - The PR's head commit now; `None` when unknown
fn stale_message(pr: u64, approved: &str, current: Option<&str>) -> String {
    format!(
        "PR #{pr} changed since you approved it ({} → {}); run the command again",
        short(approved),
        current.map_or_else(|| "unknown".to_string(), short)
    )
}

/// A commit for messages: its first 7 characters, escaped (it comes from
/// GitHub).
///
/// # Arguments
///
/// * `commit` - The commit SHA
pub fn short(commit: &str) -> String {
    printable(&commit.chars().take(7).collect::<String>())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use apvm_core::container::{Kind, Presence};

    use super::*;
    use crate::commands::inventory::Note;
    use crate::prompt;

    /// The head commit of the fork PR in these tests.
    const SHA: &str = "c45bc8f0123456789abcdef0123456789abcdef0";
    /// The registry repository in these tests.
    const REGISTRY: &str = "wp-media/wp-rocket";

    /// Recommends nothing.
    const SILENT: Advisor = Advisor::warn_only();

    /// The terms of a build of [`REGISTRY`]'s plugin.
    fn terms(trust: bool, advisor: &Advisor) -> Terms<'_> {
        Terms {
            trust,
            registry: REGISTRY,
            advisor,
            told: None,
        }
    }

    /// The core's refusal of PR #9172 from a fork at `commit`.
    fn not_approved(commit: Option<&str>) -> Error {
        Error::ForkNotApproved {
            pr: 9172,
            head_repo: Some("jay23606/wp-rocket".to_string()),
            head_label: Some("jay23606:fix".to_string()),
            commit: commit.map(str::to_string),
            in_container: false,
        }
    }

    /// The core's three refusals, of a build in a container or on the system.
    fn refusals(in_container: bool) -> [Error; 3] {
        let commit = Some(SHA.to_string());
        [
            Error::ForkNotApproved {
                pr: 9172,
                head_repo: Some("jay23606/wp-rocket".to_string()),
                head_label: None,
                commit: commit.clone(),
                in_container,
            },
            Error::LocalRepoNotTrusted {
                path: "/src/wp-rocket".into(),
                origin: None,
                reason: Box::new(apvm_core::git::UntrustedReason::NoOrigin),
                commit: SHA.to_string(),
                in_container,
            },
            Error::SourceRepoNotTrusted {
                repo: "jay23606/wp-rocket".to_string(),
                reference: "develop".to_string(),
                commit,
                in_container,
            },
        ]
    }

    /// The three questions about a build of `registry`'s plugin.
    fn questions(registry: &str, in_container: bool) -> Vec<String> {
        let question = |refusal| {
            let mut asked = String::new();
            let mut ask = |question: &str| {
                asked = question.to_string();
                Ok(Some(false))
            };
            let step = next_step::<()>(Err(refusal), &ForkApproval::Deny, registry, None, &mut ask);
            assert!(matches!(step, Err(BuildFailure::NotApproved(_))));
            asked
        };
        refusals(in_container).into_iter().map(question).collect()
    }

    #[test]
    fn each_question_tells_of_private_libraries_that_the_code_gets() {
        // T7, below the rest of T6
        let line = "you install it on.\n   It also gets the 3 private libraries backwpup needs, \
                    with their history, and could send them out.\n   Commit: c45bc8f\n";
        let backwpup = questions("wp-media/backwpup-pro", true);
        assert_eq!(backwpup.len(), 3);
        for question in backwpup {
            assert!(question.contains(line), "{question}");
        }
        // Not where it gets none: on the system Composer fetches them, and
        // other plugins have none
        let others = [
            questions("wp-media/backwpup-pro", false),
            questions(REGISTRY, true),
            questions("wp-media/imagify-plugin", true),
            questions("nobody/knows-it", true),
        ];
        for question in others.concat() {
            assert!(!question.contains("libraries"), "{question}");
        }
    }

    #[test]
    fn each_question_tells_what_the_scripts_reach_where_they_would_run() {
        // The words between the first line and the commit, as planned (T6)
        let in_container = |whose: &str| {
            format!(
                "   Building it runs that {whose}'s npm/composer scripts in a container: they \
                 cannot read your files,\n   \
                 keys or token, but they can reach the internet, your network and services on \
                 this machine.\n   \
                 The zip holds this code: continue only if you trust it on the sites you install \
                 it on.\n"
            )
        };
        let on_system = |whose: &str| {
            format!(
                "   Building it runs that {whose}'s npm/composer scripts on this machine, with \
                 your\n   \
                 permissions (files, SSH keys, tokens). Continue only if you trust this code.\n"
            )
        };
        for is_inside in [false, true] {
            let whose = ["fork", "code", "code"];
            for (refusal, whose) in refusals(is_inside).into_iter().zip(whose) {
                let mut asked = String::new();
                let mut ask = |question: &str| {
                    asked = question.to_string();
                    Ok(Some(true))
                };
                let step =
                    next_step::<()>(Err(refusal), &ForkApproval::Deny, REGISTRY, None, &mut ask);
                let approved = Step::Retry(ForkApproval::Commit(SHA.to_string()));
                assert_eq!(step.expect("approved"), approved);
                let expected = if is_inside {
                    in_container(whose)
                } else {
                    on_system(whose)
                };
                let (_, rest) = asked.split_once('\n').expect("lines");
                let end = "   Commit: c45bc8f\nBuild it? [y/N] ";
                assert_eq!(rest, format!("{expected}{end}"));
            }
        }
    }

    /// Run [`run_approved`] against a fake core gate: it refuses with
    /// `refusal` under [`ForkApproval::Deny`] and builds under any other
    /// approval. Returns the result, each attempt's arguments, and every
    /// question asked.
    async fn run(
        trust: bool,
        refusal: fn() -> Error,
        ask: &mut dyn FnMut(&str) -> io::Result<Option<bool>>,
    ) -> (
        Result<&'static str, BuildFailure>,
        Vec<(ForkApproval, bool)>,
        Vec<String>,
    ) {
        let attempts = RefCell::new(Vec::new());
        let questions = RefCell::new(Vec::new());
        let mut recording = |question: &str| {
            questions.borrow_mut().push(question.to_string());
            ask(question)
        };
        let result = run_approved(terms(trust, &SILENT), &mut recording, |approval, first| {
            attempts.borrow_mut().push((approval.clone(), first));
            // A regression that retries forever fails here instead of hanging.
            assert!(attempts.borrow().len() <= 2, "more than one retry");
            async move {
                match approval {
                    ForkApproval::Deny => Err(refusal()),
                    _ => Ok("built"),
                }
            }
        })
        .await;
        (result, attempts.into_inner(), questions.into_inner())
    }

    /// [`run`] of a fork PR with a known commit, answering `answer` on a
    /// terminal through the real prompt reader.
    async fn run_answering(
        answer: &str,
    ) -> (
        Result<&'static str, BuildFailure>,
        Vec<(ForkApproval, bool)>,
        Vec<String>,
    ) {
        let mut ask = |question: &str| {
            prompt::ask_ending_line(question, &mut answer.as_bytes(), &mut io::sink()).map(Some)
        };
        run(false, || not_approved(Some(SHA)), &mut ask).await
    }

    /// The message of a [`BuildFailure::NotApproved`], else a test failure.
    fn refusal(result: Result<&'static str, BuildFailure>) -> String {
        match result {
            Err(BuildFailure::NotApproved(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// The refusal of a platform that cannot build the plugin.
    fn elsewhere() -> Error {
        Error::PlatformUnsupported {
            project: "imagify".into(),
            platform: "windows".into(),
            reason: "Build it in a container.".into(),
        }
    }

    /// What the core refuses first is advised about with `advisor`, and
    /// answered `answer`: how it ends, what was asked and what is kept.
    async fn run_advised(
        advisor: &Advisor,
        refusal: &dyn Fn() -> Error,
        answer: Option<bool>,
    ) -> (Result<ForkApproval, BuildFailure>, Vec<String>, Vec<Note>) {
        let mut questions = Vec::new();
        let mut ask = |question: &str| {
            questions.push(question.to_string());
            Ok(answer)
        };
        let told = BuildNotes::default();
        let terms = Terms {
            told: Some(&told),
            ..terms(false, advisor)
        };
        let result = run_approved(terms, &mut ask, |approval, _| async {
            match approval {
                ForkApproval::Deny => Err(refusal()),
                given => Ok(given),
            }
        })
        .await;
        (result, questions, told.take(true))
    }

    #[tokio::test]
    async fn the_advice_is_in_the_question_or_after_a_refusal_nobody_was_asked_about() {
        let tail = [
            "The scripts then run in a container and cannot read your files, keys or token.",
            "They still reach the internet and your network, and the zip still holds this code.",
        ];
        for (presence, first) in [
            (Presence::Usable(Kind::Docker), "Safer: add --container."),
            (
                Presence::Silent(Kind::Podman),
                "Safer: add --container (podman is installed, but gave no usable answer in time: \
                 check that it runs).",
            ),
            (
                Presence::Absent { wanted: None },
                "Safer: install Docker, or Podman 4.0 or later, and add --container.",
            ),
            (
                Presence::Absent {
                    wanted: Some(Kind::Podman),
                },
                "Safer: install podman 4.0 or later, or choose no engine (apvm config unset \
                 container-engine), and add --container.",
            ),
        ] {
            let advisor = Advisor::knowing(presence);
            let lines = [first, tail[0], tail[1]];
            let note = Note {
                kind: "container_advice",
                message: lines.join(" "),
            };
            for index in 0..3 {
                let refusal = || refusals(false).into_iter().nth(index).expect("three");
                let (plain, unadvised, nothing) = run_advised(&SILENT, &refusal, None).await;
                assert!(nothing.is_empty());

                let (result, asked, told) = run_advised(&advisor, &refusal, None).await;
                let refused = result.expect_err("nobody to ask").to_string();
                let expected = format!("{}\n{}", plain.expect_err("refused"), note.message);
                assert_eq!(refused, expected);
                assert_eq!(told, std::slice::from_ref(&note));
                // Asked as before, but for the lines before the commit's
                let commit = "   Commit: c45bc8f\nBuild it? [y/N] ";
                let (before, _) = unadvised[0].split_once(commit).expect("a commit");
                let lines = lines.map(|line| format!("   {line}\n")).concat();
                assert_eq!(asked, [format!("{before}{lines}{commit}")]);

                let (result, _, told) = run_advised(&advisor, &refusal, Some(false)).await;
                let declined = result.expect_err("declined").to_string();
                assert!(!declined.contains("--container"), "{declined}");
                assert_eq!(told, std::slice::from_ref(&note));
                let (result, asked, _) = run_advised(&advisor, &refusal, Some(true)).await;
                assert_eq!(result.expect("built"), ForkApproval::Commit(SHA.into()));
                assert_eq!(asked.len(), 1);
            }
        }
    }

    /// Who follows the advice gives them to that code: in the question a line
    /// more, and after the refusal.
    #[tokio::test]
    async fn the_advice_tells_of_the_private_libraries_that_the_code_would_get() {
        let line = "They also get the 3 private libraries backwpup needs, with their history, and \
                    could send them out.";
        let advisor = Advisor::knowing(Presence::Usable(Kind::Docker));
        for (registry, count) in [("wp-media/backwpup-pro", 1), (REGISTRY, 0)] {
            for index in 0..3 {
                for answer in [None, Some(false)] {
                    let told = BuildNotes::default();
                    let terms = Terms {
                        told: Some(&told),
                        registry,
                        ..terms(false, &advisor)
                    };
                    let mut asked = String::new();
                    let mut ask = |question: &str| {
                        asked = question.to_string();
                        Ok(answer)
                    };
                    let refuse = |_, _| async {
                        Err::<(), _>(refusals(false).into_iter().nth(index).expect("three"))
                    };
                    let refused = run_approved(terms, &mut ask, refuse).await;
                    let refused = refused.expect_err("refused").to_string();
                    let end = format!("holds this code.\n   {line}\n   Commit: ");
                    assert_eq!(asked.matches(&end).count(), count, "{asked}");
                    let after = if answer.is_none() { count } else { 0 };
                    assert_eq!(refused.matches(line).count(), after, "{refused}");
                    let notes = told.take(true);
                    assert_eq!(notes[0].message.ends_with(line), count == 1);
                }
            }
        }
    }

    #[tokio::test]
    async fn without_a_known_commit_the_advice_follows_the_refusal() {
        let advisor = Advisor::knowing(Presence::Absent { wanted: None });
        let refusals: [&dyn Fn() -> Error; 2] = [&|| not_approved(None), &|| source_refused(None)];
        for refusal in refusals {
            let (result, asked, told) = run_advised(&advisor, refusal, Some(true)).await;
            let refused = result.expect_err("no commit to approve").to_string();
            assert!(
                refused.contains("\nSafer: install Docker, or Podman"),
                "{refused}"
            );
            assert_eq!((asked.len(), told.len()), (0, 1));
        }
    }

    #[tokio::test]
    async fn no_container_is_recommended_for_one_or_where_it_would_not_help() {
        let advisor = Advisor::knowing(Presence::Usable(Kind::Docker));
        for index in 0..3 {
            let refusal = || refusals(true).into_iter().nth(index).expect("three");
            for answer in [None, Some(false)] {
                let (result, asked, told) = run_advised(&advisor, &refusal, answer).await;
                let refused = result.expect_err("refused").to_string();
                assert!(
                    !format!("{refused}{asked:?}").contains("Safer"),
                    "{refused}"
                );
                assert!(told.is_empty());
            }
        }
        let broken = || Error::Build("npm ci".into());
        let (result, _, told) = run_advised(&advisor, &broken, None).await;
        assert_eq!(
            result.expect_err("broken").to_string(),
            broken().to_string()
        );
        assert!(told.is_empty());
    }

    #[tokio::test]
    async fn a_platform_that_cannot_build_it_is_followed_by_how_to_add_a_container() {
        for (presence, line) in [
            (
                Presence::Usable(Kind::Podman),
                "Add --container (podman is ready).",
            ),
            (
                Presence::Silent(Kind::Docker),
                "Add --container (docker is installed, but gave no usable answer in time: check that \
                 it runs).",
            ),
            (
                Presence::Absent { wanted: None },
                "Install Docker, or Podman 4.0 or later, and add --container.",
            ),
            (
                Presence::Foreign {
                    wanted: Some(Kind::Docker),
                },
                "Let docker work with Docker (DOCKER_HOST, docker context), or choose no engine \
                 (apvm config unset container-engine), and add --container.",
            ),
        ] {
            let advisor = Advisor::knowing(presence);
            let (result, asked, told) = run_advised(&advisor, &elsewhere, Some(true)).await;
            let refused = result.expect_err("refused");
            assert_eq!(refused.to_string(), format!("{}\n{line}", elsewhere()));
            assert!(asked.is_empty());
            let note = Note {
                kind: "container_advice",
                message: line.into(),
            };
            assert_eq!(told, [note]);
        }
        let (result, _, told) = run_advised(&SILENT, &elsewhere, None).await;
        let refused = result.expect_err("refused").to_string();
        assert_eq!(refused, elsewhere().to_string());
        assert!(told.is_empty());
    }

    #[test]
    fn fork_prompt_names_the_fork_the_registry_and_the_commit() {
        let fork = Fork {
            pr: 9172,
            head_repo: Some("jay23606/wp-rocket".to_string()),
            head_label: Some("jay23606:fix".to_string()),
        };
        assert_eq!(
            fork_prompt(&fork, SHA, REGISTRY, Place::System(None)),
            "⚠  PR #9172 comes from a fork (jay23606/wp-rocket), not from wp-media/wp-rocket.\n   \
             Building it runs that fork's npm/composer scripts on this machine, with your\n   \
             permissions (files, SSH keys, tokens). Continue only if you trust this code.\n   \
             Commit: c45bc8f\n\
             Build it? [y/N] "
        );
    }

    #[test]
    fn fork_origin_prefers_the_repo_then_the_label_and_escapes_them() {
        let fork = |head_repo: Option<&str>, head_label: Option<&str>| Fork {
            pr: 1,
            head_repo: head_repo.map(str::to_string),
            head_label: head_label.map(str::to_string),
        };
        assert_eq!(fork_origin(&fork(Some("a/r"), Some("a:b"))), "a/r");
        assert_eq!(fork_origin(&fork(None, Some("a:b"))), "a:b");
        assert_eq!(
            fork_origin(&fork(None, None)),
            "deleted or unknown repository"
        );
        // A forged line or a terminal escape in a GitHub name stays visible text.
        let prompt = fork_prompt(
            &fork(Some("a/r\n\u{1b}[2J"), None),
            "\u{202e}x",
            REGISTRY,
            Place::System(None),
        );
        assert!(prompt.contains("(a/r\\u{a}\\u{1b}[2J)"), "{prompt}");
        assert!(prompt.contains("Commit: \\u{202e}x\n"), "{prompt}");
    }

    #[tokio::test]
    async fn only_y_and_yes_build_and_the_retry_is_bound_to_the_commit() {
        for answer in ["y\n", "yes\n", " YES \n", "Y"] {
            let (result, attempts, questions) = run_answering(answer).await;
            assert_eq!(result.expect("approved"), "built", "{answer:?}");
            assert_eq!(
                attempts,
                [
                    (ForkApproval::Deny, true),
                    (ForkApproval::Commit(SHA.to_string()), false)
                ],
                "{answer:?}"
            );
            assert_eq!(questions.len(), 1, "{answer:?}");
            assert!(questions[0].ends_with("Build it? [y/N] "), "{answer:?}");
        }
    }

    #[tokio::test]
    async fn any_other_answer_or_end_of_input_builds_nothing() {
        for answer in ["n\n", "no\n", "\n", "", "ye\n", "nope\ny\n"] {
            let (result, attempts, questions) = run_answering(answer).await;
            assert_eq!(
                refusal(result),
                "PR #9172 is from a fork and was not approved; nothing was built",
                "{answer:?}"
            );
            assert_eq!(attempts, [(ForkApproval::Deny, true)], "{answer:?}");
            assert_eq!(questions.len(), 1, "{answer:?}");
        }
    }

    #[tokio::test]
    async fn without_a_terminal_it_refuses_naming_trust_fork() {
        let (result, attempts, questions) =
            run(false, || not_approved(Some(SHA)), &mut |_| Ok(None)).await;
        assert_eq!(
            refusal(result),
            "PR #9172 is from a fork; re-run with --trust-fork to build it"
        );
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
        assert_eq!(questions.len(), 1, "asked, but nobody could answer");
    }

    #[tokio::test]
    async fn trust_fork_builds_without_asking() {
        let (result, attempts, questions) =
            run(true, || not_approved(Some(SHA)), &mut |_| Ok(Some(false))).await;
        assert_eq!(result.expect("trusted"), "built");
        assert_eq!(attempts, [(ForkApproval::Any, true)]);
        assert!(questions.is_empty());
    }

    #[tokio::test]
    async fn an_unknown_commit_is_never_asked_about() {
        let (result, attempts, questions) =
            run(false, || not_approved(None), &mut |_| Ok(Some(true))).await;
        let message = refusal(result);
        assert!(message.starts_with("PR #9172 is from a fork and its head commit is unknown"));
        assert!(message.ends_with("re-run with --trust-fork to build it"));
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
        assert!(questions.is_empty());
    }

    #[tokio::test]
    async fn a_pr_that_moved_after_the_approval_is_refused() {
        let stale = || Error::ForkApprovalStale {
            pr: 9172,
            approved: SHA.to_string(),
            current: Some("def5678".repeat(5) + "abcde"),
        };
        let mut attempts = 0;
        let mut yes = |_: &str| Ok(Some(true));
        let result: Result<(), _> = run_approved(terms(false, &SILENT), &mut yes, |approval, _| {
            attempts += 1;
            // A regression that retries forever fails here instead of hanging.
            assert!(attempts <= 2, "more than one retry");
            async move {
                match approval {
                    ForkApproval::Deny => Err(not_approved(Some(SHA))),
                    _ => Err(stale()),
                }
            }
        })
        .await;
        assert_eq!(attempts, 2);
        let Err(BuildFailure::NotApproved(message)) = result else {
            panic!("expected a refusal, got {result:?}");
        };
        assert_eq!(
            message,
            "PR #9172 changed since you approved it (c45bc8f → def5678); run the command again"
        );
    }

    #[test]
    fn ask_if_visible_asks_only_when_stderr_is_a_terminal() {
        let mut asked = Vec::new();
        let answer = ask_if_visible(false, "Go?", |q| {
            asked.push(q.to_string());
            Ok(Some(true))
        });
        assert_eq!(answer.expect("no I/O"), None, "hidden question: refused");
        assert!(asked.is_empty());
        let answer = ask_if_visible(true, "Go?", |q| {
            asked.push(q.to_string());
            Ok(Some(true))
        });
        assert_eq!(answer.expect("no I/O"), Some(true));
        assert_eq!(asked, ["Go?"]);
    }

    #[test]
    fn a_code_trust_question_discards_typed_ahead_input_before_reading() {
        let calls = RefCell::new(Vec::new());
        let flush = || calls.borrow_mut().push("flush".to_string());
        let ask = |question: &str| {
            calls.borrow_mut().push(format!("read {question}"));
            Ok(Some(true))
        };
        let answer = ask_fresh(true, "Build it?", flush, ask).expect("no I/O");
        assert_eq!(answer, Some(true));
        assert_eq!(calls.take(), ["flush", "read Build it?"]);
        // Not asked (stderr hidden): nothing flushed, nothing read.
        let flush = || calls.borrow_mut().push("flush".to_string());
        let ask = |_: &str| {
            calls.borrow_mut().push("read".to_string());
            Ok(Some(true))
        };
        assert_eq!(
            ask_fresh(false, "Build it?", flush, ask).expect("no I/O"),
            None
        );
        assert!(calls.take().is_empty());
        // A failed read stays an error, never an approval.
        let failed = ask_fresh(
            true,
            "Build it?",
            || {},
            |_| Err(io::Error::other("closed")),
        );
        assert!(failed.is_err());
    }

    #[test]
    fn registry_name_is_owner_slash_repo() {
        let registry = apvm_core::projects::ProjectRegistry::with_known_projects();
        let project = registry.get("imagify").expect("known");
        assert_eq!(
            registry_name(project),
            format!("{}/{}", project.owner, project.repo)
        );
        assert_eq!(registry_name(project), "wp-media/imagify-plugin");
    }

    #[test]
    fn stale_message_says_when_the_current_commit_is_unknown() {
        assert_eq!(
            stale_message(3, SHA, None),
            "PR #3 changed since you approved it (c45bc8f → unknown); run the command again"
        );
    }

    #[tokio::test]
    async fn other_errors_pass_through_unasked() {
        let (result, attempts, questions) =
            run(false, || Error::Git("boom".to_string()), &mut |_| {
                Ok(Some(true))
            })
            .await;
        let Err(BuildFailure::Core(Error::Git(message))) = result else {
            panic!("expected the core error, got {result:?}");
        };
        assert_eq!(message, "boom");
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
        assert!(questions.is_empty());
    }

    #[tokio::test]
    async fn a_failed_question_is_an_io_error() {
        let (result, _, _) = run(false, || not_approved(Some(SHA)), &mut |_| {
            Err(io::Error::other("closed"))
        })
        .await;
        let Err(BuildFailure::Core(Error::Io(error))) = result else {
            panic!("expected an I/O error, got {result:?}");
        };
        assert_eq!(error.to_string(), "closed");
    }

    #[test]
    fn a_refusal_under_an_approval_is_final() {
        // The core never refuses a `Commit`/`Any` run with ForkNotApproved;
        // if it did, asking again could loop, so it is reported instead.
        for approval in [ForkApproval::Any, ForkApproval::Commit(SHA.to_string())] {
            let mut asked = false;
            let mut ask = |_: &str| {
                asked = true;
                Ok(Some(true))
            };
            let step = next_step::<()>(
                Err(not_approved(Some(SHA))),
                &approval,
                REGISTRY,
                None,
                &mut ask,
            );
            assert!(
                matches!(step, Err(BuildFailure::Core(Error::ForkNotApproved { .. }))),
                "{approval:?}"
            );
            assert!(!asked, "{approval:?}");
        }
    }

    /// The core's refusal of a `--repo` clone with a foreign `origin` at
    /// [`SHA`].
    fn local_refused() -> Error {
        Error::LocalRepoNotTrusted {
            path: std::path::PathBuf::from("/src/wp-rocket"),
            origin: Some("https://github.com/jay23606/wp-rocket".to_string()),
            reason: Box::new(apvm_core::git::UntrustedReason::ForeignOrigin {
                url: "https://github.com/jay23606/wp-rocket".to_string(),
            }),
            commit: SHA.to_string(),
            in_container: false,
        }
    }

    #[tokio::test]
    async fn an_approved_local_repository_is_retried_bound_to_its_commit() {
        let (result, attempts, questions) =
            run(false, local_refused, &mut |_| Ok(Some(true))).await;
        assert_eq!(result.expect("approved"), "built");
        assert_eq!(
            attempts,
            [
                (ForkApproval::Deny, true),
                (ForkApproval::Commit(SHA.to_string()), false)
            ]
        );
        assert_eq!(questions.len(), 1);
        assert!(
            questions[0].starts_with(
                "⚠  /src/wp-rocket is not a repository of wp-media on github.com \
                 (origin: https://github.com/jay23606/wp-rocket).\n"
            ),
            "{}",
            questions[0]
        );
        assert!(questions[0].ends_with("Commit: c45bc8f\nBuild it? [y/N] "));
    }

    #[tokio::test]
    async fn a_local_repository_is_refused_when_declined_or_not_askable() {
        let (result, attempts, _) = run(false, local_refused, &mut |_| Ok(Some(false))).await;
        assert_eq!(
            refusal(result),
            "Local repository '/src/wp-rocket' was not approved; nothing was built"
        );
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
        let (result, attempts, _) = run(false, local_refused, &mut |_| Ok(None)).await;
        assert_eq!(
            refusal(result),
            "Local repository '/src/wp-rocket' is not a repository of wp-media on github.com \
             (origin: https://github.com/jay23606/wp-rocket); re-run with --trust-fork to \
             build it"
        );
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
    }

    #[tokio::test]
    async fn trust_fork_builds_a_local_repository_without_asking() {
        let (result, attempts, questions) =
            run(true, local_refused, &mut |_| Ok(Some(false))).await;
        assert_eq!(result.expect("trusted"), "built");
        assert_eq!(attempts, [(ForkApproval::Any, true)]);
        assert!(questions.is_empty());
    }

    #[tokio::test]
    async fn a_local_repository_that_moved_after_the_approval_is_refused() {
        let mut attempts = 0;
        let mut yes = |_: &str| Ok(Some(true));
        let result: Result<(), _> = run_approved(terms(false, &SILENT), &mut yes, |approval, _| {
            attempts += 1;
            // A regression that retries forever fails here instead of hanging.
            assert!(attempts <= 2, "more than one retry");
            async move {
                match approval {
                    ForkApproval::Deny => Err(local_refused()),
                    // HEAD moved: the core refuses the approval of the old commit.
                    _ => Err(Error::LocalRepoNotTrusted {
                        path: std::path::PathBuf::from("/src/wp-rocket"),
                        origin: None,
                        reason: Box::new(apvm_core::git::UntrustedReason::NoOrigin),
                        commit: "def5678".repeat(5) + "abcde",
                        in_container: false,
                    }),
                }
            }
        })
        .await;
        assert_eq!(attempts, 2);
        let Err(BuildFailure::NotApproved(message)) = result else {
            panic!("expected a refusal, got {result:?}");
        };
        assert_eq!(
            message,
            "Local repository '/src/wp-rocket' changed since you approved it \
             (c45bc8f → def5678); run the command again"
        );
    }

    #[tokio::test]
    async fn a_head_moved_to_a_trusted_commit_after_the_approval_is_not_built() {
        // The question showed one commit; HEAD then moved to a commit the
        // core would trust. The core refuses the stale approval anyway and
        // the refusal is shown, asked once, never built.
        let moved = || Error::LocalApprovalStale {
            path: std::path::PathBuf::from("/src/wp-rocket"),
            approved: SHA.to_string(),
            current: "869d030".repeat(5) + "869d0",
        };
        let mut attempts = Vec::new();
        let mut asked = 0;
        let mut yes = |_: &str| {
            asked += 1;
            Ok(Some(true))
        };
        let result: Result<(), _> = run_approved(terms(false, &SILENT), &mut yes, |approval, _| {
            attempts.push(approval.clone());
            assert!(attempts.len() <= 2, "more than one retry");
            async move {
                match approval {
                    ForkApproval::Deny => Err(local_refused()),
                    _ => Err(moved()),
                }
            }
        })
        .await;
        assert_eq!(
            attempts,
            [ForkApproval::Deny, ForkApproval::Commit(SHA.to_string())]
        );
        assert_eq!(asked, 1);
        let Err(BuildFailure::NotApproved(message)) = result else {
            panic!("expected a refusal, got {result:?}");
        };
        let expected = "Local repository '/src/wp-rocket' changed since you approved it \
                        (c45bc8f → 869d030); run the command again";
        assert_eq!(message, expected);
        // The same text as the core's own message for it.
        assert_eq!(moved().to_string(), expected);
    }

    #[test]
    fn a_local_refusal_under_any_is_reported_unasked() {
        let mut asked = false;
        let mut ask = |_: &str| {
            asked = true;
            Ok(Some(true))
        };
        let step = next_step::<()>(
            Err(local_refused()),
            &ForkApproval::Any,
            REGISTRY,
            None,
            &mut ask,
        );
        assert!(
            matches!(
                step,
                Err(BuildFailure::Core(Error::LocalRepoNotTrusted { .. }))
            ),
            "{step:?}"
        );
        assert!(!asked);
    }

    #[test]
    fn a_stale_local_approval_is_refused_without_asking() {
        // Whatever the attempt ran with, a stale approval is never re-asked:
        // the user reviews the new commit by running the command again.
        for approval in [
            ForkApproval::Deny,
            ForkApproval::Commit(SHA.to_string()),
            ForkApproval::Any,
        ] {
            let mut asked = false;
            let mut ask = |_: &str| {
                asked = true;
                Ok(Some(true))
            };
            let stale = Error::LocalApprovalStale {
                path: std::path::PathBuf::from("/src/x\n\u{1b}[2J"),
                approved: SHA.to_string(),
                current: "869d030".repeat(5) + "869d0",
            };
            let step = next_step::<()>(Err(stale), &approval, REGISTRY, None, &mut ask);
            let Err(BuildFailure::NotApproved(message)) = step else {
                panic!("{approval:?}: expected a refusal, got {step:?}");
            };
            assert_eq!(
                message,
                "Local repository '/src/x\\u{a}\\u{1b}[2J' changed since you approved it \
                 (c45bc8f → 869d030); run the command again",
                "{approval:?}"
            );
            assert!(!asked, "{approval:?}");
        }
    }

    /// The other repository of these tests (GitHub's canonical name).
    const OTHER: &str = "jay23606/wp-rocket";

    /// The core's refusal of `pr:1` of [`OTHER`] at `commit`.
    fn source_refused(commit: Option<&str>) -> Error {
        Error::SourceRepoNotTrusted {
            repo: OTHER.to_string(),
            reference: "pr:1".to_string(),
            commit: commit.map(str::to_string),
            in_container: false,
        }
    }

    /// The core's refusal of an approval of [`SHA`] in [`OTHER`] that now
    /// resolves to `current`.
    fn source_stale(current: Option<&str>) -> Error {
        Error::SourceRepoApprovalStale {
            repo: OTHER.to_string(),
            approved: SHA.to_string(),
            current: current.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn an_approved_source_repo_is_retried_bound_to_its_commit() {
        let (result, attempts, questions) =
            run(false, || source_refused(Some(SHA)), &mut |_| Ok(Some(true))).await;
        assert_eq!(result.expect("approved"), "built");
        assert_eq!(
            attempts,
            [
                (ForkApproval::Deny, true),
                (ForkApproval::Commit(SHA.to_string()), false)
            ]
        );
        assert_eq!(questions.len(), 1);
        assert!(
            questions[0].starts_with(
                "⚠  This build uses code from jay23606/wp-rocket, not from wp-media/wp-rocket.\n"
            ),
            "{}",
            questions[0]
        );
        assert!(questions[0].ends_with("Commit: c45bc8f\nBuild it? [y/N] "));
    }

    #[tokio::test]
    async fn a_source_repo_is_refused_naming_trust_fork_when_declined_or_not_askable() {
        let (result, attempts, questions) = run(false, || source_refused(Some(SHA)), &mut |_| {
            Ok(Some(false))
        })
        .await;
        assert_eq!(
            refusal(result),
            "Code from jay23606/wp-rocket was not approved; nothing was built (--trust-fork \
             builds it without asking)"
        );
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
        assert_eq!(questions.len(), 1);
        let (result, attempts, _) =
            run(false, || source_refused(Some(SHA)), &mut |_| Ok(None)).await;
        assert_eq!(
            refusal(result),
            "Repository jay23606/wp-rocket is not wp-media/wp-rocket's own code; re-run with \
             --trust-fork to build it"
        );
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
    }

    #[tokio::test]
    async fn trust_fork_builds_a_source_repo_without_asking() {
        let (result, attempts, questions) =
            run(true, || source_refused(Some(SHA)), &mut |_| Ok(Some(false))).await;
        assert_eq!(result.expect("trusted"), "built");
        assert_eq!(attempts, [(ForkApproval::Any, true)]);
        assert!(questions.is_empty());
    }

    #[tokio::test]
    async fn a_source_repo_with_an_unknown_commit_is_never_asked_about() {
        let (result, attempts, questions) =
            run(false, || source_refused(None), &mut |_| Ok(Some(true))).await;
        assert_eq!(
            refusal(result),
            "'pr:1' of jay23606/wp-rocket has no known commit, so it can't be approved for one \
             commit; re-run with --trust-fork to build it"
        );
        assert_eq!(attempts, [(ForkApproval::Deny, true)]);
        assert!(questions.is_empty());
    }

    #[tokio::test]
    async fn a_source_repo_that_moved_after_the_approval_is_refused() {
        let mut attempts = 0;
        let mut yes = |_: &str| Ok(Some(true));
        let result: Result<(), _> = run_approved(terms(false, &SILENT), &mut yes, |approval, _| {
            attempts += 1;
            // A regression that retries forever fails here instead of hanging.
            assert!(attempts <= 2, "more than one retry");
            async move {
                match approval {
                    ForkApproval::Deny => Err(source_refused(Some(SHA))),
                    _ => Err(source_stale(Some(&("def5678".repeat(5) + "abcde")))),
                }
            }
        })
        .await;
        assert_eq!(attempts, 2);
        let Err(BuildFailure::NotApproved(message)) = result else {
            panic!("expected a refusal, got {result:?}");
        };
        assert_eq!(
            message,
            "Repository jay23606/wp-rocket changed since you approved it (c45bc8f → def5678); \
             run the command again"
        );
    }

    #[test]
    fn a_stale_source_repo_approval_is_refused_without_asking() {
        for approval in [
            ForkApproval::Deny,
            ForkApproval::Commit(SHA.to_string()),
            ForkApproval::Any,
        ] {
            for current in [Some("869d030".repeat(5) + "869d0"), None] {
                let mut asked = false;
                let mut ask = |_: &str| {
                    asked = true;
                    Ok(Some(true))
                };
                let stale = source_stale(current.as_deref());
                let step = next_step::<()>(Err(stale), &approval, REGISTRY, None, &mut ask);
                assert!(
                    matches!(&step, Err(BuildFailure::NotApproved(message))
                        if message.starts_with("Repository jay23606/wp-rocket changed since")),
                    "{approval:?} {current:?}: {step:?}"
                );
                assert!(!asked, "{approval:?} {current:?}");
            }
        }
    }

    #[test]
    fn an_untrusted_source_repo_under_an_approval_is_final() {
        // The core never refuses a `Commit`/`Any` run as untrusted (a moved
        // commit is `SourceRepoApprovalStale`); if it did, asking again
        // could loop, so it is reported instead.
        for approval in [ForkApproval::Any, ForkApproval::Commit(SHA.to_string())] {
            for commit in [Some(SHA), None] {
                let mut asked = false;
                let mut ask = |_: &str| {
                    asked = true;
                    Ok(Some(true))
                };
                let refused = Err(source_refused(commit));
                let step = next_step::<()>(refused, &approval, REGISTRY, None, &mut ask);
                assert!(
                    matches!(
                        step,
                        Err(BuildFailure::Core(Error::SourceRepoNotTrusted { .. }))
                    ),
                    "{approval:?}: {step:?}"
                );
                assert!(!asked, "{approval:?}");
            }
        }
    }

    #[tokio::test]
    async fn one_yes_passes_both_gates_of_a_fork_pr_in_another_repository() {
        // The core checks the source repository, then the fork PR, against
        // the same approval and the same resolved commit (`trust.rs`): a
        // `Commit` of the head approved at the first question passes both,
        // so no fork question follows.
        let gates = |approval: &ForkApproval| match approval {
            ForkApproval::Deny => Err(source_refused(Some(SHA))),
            ForkApproval::Commit(approved) if approved != SHA => Err(source_stale(Some(SHA))),
            _ => Ok("built"),
        };
        let mut questions = Vec::new();
        let mut yes = |question: &str| {
            questions.push(question.to_string());
            Ok(Some(true))
        };
        let result = run_approved(terms(false, &SILENT), &mut yes, |approval, _| {
            let outcome = gates(&approval);
            async move { outcome }
        })
        .await;
        assert_eq!(result.expect("approved once"), "built");
        assert_eq!(questions.len(), 1, "{questions:?}");
        assert!(questions[0].contains("code from jay23606/wp-rocket"));
    }

    #[test]
    fn a_build_stopped_at_a_limit_names_the_option_that_raises_it() {
        let stopped = |secs, step: Option<&str>| {
            BuildFailure::from(Error::BuildTimedOut {
                limit: std::time::Duration::from_secs(secs),
                step: step.map(str::to_string),
            })
            .to_string()
        };
        assert_eq!(
            stopped(1800, Some("npm ci")),
            "The build was stopped: step 'npm ci' did not finish within 30 min \
             (raise it with --step-timeout <SECS>)"
        );
        assert_eq!(
            stopped(3600, None),
            "The build was stopped: it did not finish within 1 h (raise it with --timeout <SECS>)"
        );
        // Nothing longer is accepted.
        assert_eq!(
            stopped(86_400, None),
            "The build was stopped: it did not finish within 24 h"
        );
    }

    #[test]
    fn a_reached_limit_names_the_option_of_the_command_that_ran_the_build() {
        let stopped = |secs, step: Option<&str>| Error::BuildTimedOut {
            limit: std::time::Duration::from_secs(secs),
            step: step.map(str::to_string),
        };
        for (options, build, step) in [
            (&BUILD_LIMITS, "--timeout", "--step-timeout"),
            (&INSTALL_LIMITS, "--build-timeout", "--build-step-timeout"),
        ] {
            for (error, expected) in [
                (stopped(3600, None), Some(build)),
                (stopped(1800, Some("npm ci")), Some(step)),
                (stopped(86_399, None), Some(build)),
                // Nothing longer is accepted.
                (stopped(86_400, None), None),
                (stopped(86_400, Some("npm ci")), None),
                (Error::Build("npm ci failed".to_string()), None),
            ] {
                assert_eq!(limit_option(&error, options), expected, "{error}");
                let advice = expected.map(|it| format!("advice: raise the limit with {it} <SECS>"));
                assert_eq!(raise_advice(&error, options), advice, "{error}");
            }
        }
    }

    #[test]
    fn build_failure_shows_the_core_message_or_the_refusal() {
        let core = BuildFailure::from(Error::Git("boom".to_string()));
        assert_eq!(core.to_string(), Error::Git("boom".to_string()).to_string());
        assert_eq!(
            BuildFailure::NotApproved("no".to_string()).to_string(),
            "no"
        );
    }
}
