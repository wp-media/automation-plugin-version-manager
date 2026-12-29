//! Error handling for N-API bindings.
//!
//! Converts Rust error types into JavaScript exceptions that are safe to throw
//! in the Node.js runtime. Errors never panic — they are always propagated
//! as `napi::Error` which becomes a JavaScript `Error` on the JS side.
//!
//! Due to the orphan rule, we cannot implement `From<apvm_core::Error> for napi::Error`
//! directly. Instead, we provide conversion functions that are used at call sites
//! via `.map_err()`.

use napi::bindgen_prelude::{JsObjectValue, JsValue, Null, Unknown};
use napi::{Env, Property, Status, ValueType};

use crate::types::{BUILD_LIMITS, LimitNames, MAX_LIMIT_MS};

/// Whether a JS exception is pending in `env`.
///
/// # Arguments
///
/// * `env` - The env of the current JS thread
///
/// # Returns
///
/// `true` when one is (`false` too if the check itself fails).
pub(crate) fn exception_pending(env: &Env) -> bool {
    let mut pending = false;
    // SAFETY: `env.raw()` is the live env of the JS thread this runs on, and
    // `pending` is a valid out-pointer for the call's duration.
    let status = unsafe { napi::sys::napi_is_exception_pending(env.raw(), &mut pending) };
    status == napi::sys::Status::napi_ok && pending
}

/// Clear the JS exception pending in `env`, if any.
///
/// Called only on the JS thread of `env`, after a best-effort JS operation
/// failed. Left pending, the exception would surface once control returns
/// to JavaScript: as uncaught after a threadsafe-function callback, or as
/// thrown by an addon call that itself succeeded.
///
/// # Arguments
///
/// * `env` - The env of the current JS thread
pub(crate) fn clear_pending_exception(env: &Env) {
    let mut exception = std::ptr::null_mut();
    // SAFETY: `env.raw()` is the live env of the JS thread this runs on, and
    // `exception` is a valid out-pointer for the call's duration.
    // With nothing pending, the call returns `undefined` and changes nothing.
    unsafe {
        napi::sys::napi_get_and_clear_last_exception(env.raw(), &mut exception);
    }
}

/// Take the JS exception pending in `env` (it is cleared) and describe it:
/// its `message` when it is a string, or the value itself when it is a
/// string; a generic description otherwise, or when reading `message`
/// throws again (that exception is cleared too).
///
/// # Arguments
///
/// * `env` - The env of the current JS thread
///
/// # Returns
///
/// `None` when nothing was pending.
pub(crate) fn take_pending_exception(env: &Env) -> Option<String> {
    if !exception_pending(env) {
        return None;
    }
    let mut exception = std::ptr::null_mut();
    // SAFETY: `env.raw()` is the live env of the JS thread this runs on, and
    // `exception` is a valid out-pointer for the call's duration.
    let status = unsafe { napi::sys::napi_get_and_clear_last_exception(env.raw(), &mut exception) };
    if status != napi::sys::Status::napi_ok || exception.is_null() {
        clear_pending_exception(env);
        return Some(THROWN.to_string());
    }
    // SAFETY: a value `napi_get_and_clear_last_exception` just returned in
    // this env, used only within this call.
    let value = unsafe { Unknown::from_raw_unchecked(env.raw(), exception) };
    let described = describe_thrown(&value);
    // A throwing `message` getter leaves its own exception: never surface it.
    clear_pending_exception(env);
    Some(described.unwrap_or_else(|| THROWN.to_string()))
}

/// How a thrown value that cannot be described is described.
const THROWN: &str = "a value that is not an Error";

/// A thrown value's text: a string, or an object's string `message`.
///
/// # Arguments
///
/// * `value` - The thrown value
fn describe_thrown(value: &Unknown<'_>) -> Option<String> {
    let text = |value: &Unknown<'_>| {
        value
            .coerce_to_string()
            .and_then(|s| s.into_utf8())
            .and_then(|s| s.into_owned())
            .ok()
    };
    match value.get_type().ok()? {
        ValueType::String => text(value),
        ValueType::Object | ValueType::Function => {
            let message: Unknown<'_> = value
                .coerce_to_object()
                .ok()?
                .get_named_property("message")
                .ok()?;
            (message.get_type().ok()? == ValueType::String)
                .then(|| text(&message))
                .flatten()
        }
        _ => None,
    }
}

/// The value of an extra property of a JS `Error` ([`js_error_with`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ErrorProp {
    /// A string.
    Text(String),
    /// A number (exact up to 2^53, as every JS number).
    Number(u64),
    /// `null`: a value that is unknown.
    Null,
}

impl ErrorProp {
    /// A string, or `null` for `None`.
    ///
    /// # Arguments
    ///
    /// * `value` - The string, when known
    pub(crate) fn text_or_null(value: Option<&str>) -> Self {
        value.map_or(Self::Null, |text| Self::Text(text.to_string()))
    }

    /// This value as the property of `name`.
    ///
    /// # Arguments
    ///
    /// * `env` - The env of the current JS thread
    /// * `name` - The property's name
    ///
    /// # Errors
    ///
    /// When the JS value cannot be created (a VM shutting down).
    fn property(&self, env: &Env, name: &str) -> napi::Result<Property> {
        let property = Property::new().with_utf8_name(name)?;
        match self {
            Self::Text(text) => property.with_napi_value(env, text.as_str()),
            // Never a JS `BigInt` (napi's `u64`): a plain number, exact for
            // every value a property here holds (PR numbers, time limits).
            Self::Number(number) => property.with_napi_value(env, *number as f64),
            Self::Null => property.with_napi_value(env, Null),
        }
    }
}

/// The extra properties of a JS `Error`: each one's camelCase name (never
/// `code` or `message`) and value.
pub(crate) type ErrorProps = Vec<(&'static str, ErrorProp)>;

/// A JS `Error` with `message` and a custom `code`, as a `napi::Error` that
/// throws (or rejects a promise with) that very object, so `code` survives.
///
/// `code` is defined as an own property, not assigned, so an accessor or a
/// read-only `code` on `Error.prototype` cannot swallow it.
///
/// # Arguments
///
/// * `env` - The env of the current JS thread
/// * `code` - The machine-readable `err.code` (e.g. `CacheCorrupted`)
/// * `message` - The human-readable `err.message`
pub(crate) fn js_error(env: &Env, code: &str, message: &str) -> napi::Error {
    js_error_with(env, code, message, &[])
}

/// [`js_error`] with more properties, defined as `code` is (e.g. `log`:
/// the run log of a call that failed after it started; `prNumber`: the
/// fork PR of a `ForkNotApproved`).
///
/// # Arguments
///
/// * `env` - The env of the current JS thread
/// * `code` - The machine-readable `err.code`
/// * `message` - The human-readable `err.message`
/// * `extra` - Each property's name and value
pub(crate) fn js_error_with(
    env: &Env,
    code: &str,
    message: &str,
    extra: &[(&str, ErrorProp)],
) -> napi::Error {
    let build = || -> napi::Result<napi::Error> {
        let mut error = env.create_error(napi::Error::new(Status::GenericFailure, message))?;
        let mut properties = vec![
            Property::new()
                .with_utf8_name("code")?
                .with_napi_value(env, code)?,
        ];
        for (name, value) in extra {
            properties.push(value.property(env, name)?);
        }
        error.define_properties(&properties)?;
        Ok(napi::Error::from(error.to_unknown()))
    };
    // Creating the object can only fail if the VM is shutting down; keep the
    // message and the closest status code then.
    build().unwrap_or_else(|_| napi::Error::new(Status::GenericFailure, message.to_string()))
}

/// An `InvalidArg` JS `Error` with `message`: the error of every argument
/// the bindings read themselves.
///
/// # Arguments
///
/// * `env` - The env of the current JS thread
/// * `message` - The human-readable `err.message`
pub(crate) fn invalid_arg(env: &Env, message: &str) -> napi::Error {
    js_error(env, Status::InvalidArg.as_ref(), message)
}

/// `.or_invalid_arg(env)` on the result of reading a JS argument, whose
/// error is a message: the message becomes an `InvalidArg` JS `Error`.
pub(crate) trait OrInvalidArg<T> {
    /// The value, or an `InvalidArg` JS `Error` with the message.
    ///
    /// # Arguments
    ///
    /// * `env` - The env of the current JS thread
    ///
    /// # Errors
    ///
    /// The `InvalidArg` error when `self` is an error.
    fn or_invalid_arg(self, env: &Env) -> napi::Result<T>;
}

impl<T> OrInvalidArg<T> for Result<T, String> {
    fn or_invalid_arg(self, env: &Env) -> napi::Result<T> {
        self.map_err(|message| invalid_arg(env, &message))
    }
}

/// The `err.code` of an `apvm-sites` error code: `InvalidArg` for bad
/// input, like every other binding; otherwise the code in PascalCase
/// (`inventory_changed` → `InventoryChanged`), so later library codes map
/// without changes here (plan §11: rejection codes are PascalCase).
///
/// # Arguments
///
/// * `code` - The library's stable code
///
/// # Returns
///
/// The JS `err.code`.
pub(crate) fn sites_error_code(code: apvm_sites::Code) -> String {
    if code == apvm_sites::Code::InvalidInput {
        return Status::InvalidArg.as_ref().to_string();
    }
    pascal_case(code.as_str())
}

/// `snake_case` → `PascalCase` (`inventory_read_only` →
/// `InventoryReadOnly`); empty words vanish (`a__b` → `AB`).
pub(crate) fn pascal_case(snake: &str) -> String {
    snake
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect()
}

/// Convert an [`apvm_core::Error`] into a [`napi::Error`].
///
/// Maps each error variant to an appropriate N-API status code:
///
/// - `ProjectNotFound`, `RepositoryNotFound`, `LocalRepo` → `InvalidArg`
/// - `PrivateRepoNoToken` → `InvalidArg` (with descriptive message)
/// - `ForkNotApproved`, `ForkApprovalStale` → `InvalidArg` (an unapproved
///   fork PR; retried with an approval of its current commit); their
///   `err.code` is their own name where [`core_error_code`] applies
/// - `LocalRepoNotTrusted`, `LocalApprovalStale` → `InvalidArg` (an
///   unapproved local repository, or one approved for another commit than
///   its ref resolves to now; retried with an approval of its current
///   commit); their `err.code` is their own name where [`core_error_code`]
///   applies
/// - `SourceRepoNotFound`, `InvalidSourceRepo` → `InvalidArg` (another
///   GitHub repository that is missing, hidden from the token, or unusable
///   as asked)
/// - `SourceRepoNotTrusted`, `SourceRepoApprovalStale` → `InvalidArg` (an
///   unapproved repository of another owner, or one approved for another
///   commit; retried with an approval of its current commit); their
///   `err.code` is their own name where [`core_error_code`] applies
/// - `Config`, `License`, `ReleaseNotFound`, `NoMatchingReleaseAssets`,
///   `ReleasesNotAvailable` → `InvalidArg`; a `License` error without a code
///   (the license file is locked or cannot be read or written) →
///   `GenericFailure`
/// - `GitHub`, `Git`, `RefNotFound`, `Build`, `Project` → `GenericFailure`
/// - `BuildTimedOut` → `GenericFailure`; its `err.code` is its own name where
///   [`core_error_code`] applies
/// - `Container` → `GenericFailure`; its `err.code` is `ContainerUnavailable`
///   or `ContainerFailed` where [`core_error_code`] applies
/// - `PlatformUnsupported` → `GenericFailure`
/// - `Io`, `Json`, `Cache`, `Update`, `Uninstall`, `Skill` → `GenericFailure`
/// - `Storage` → `InvalidArg` for `InvalidInput`/`SourceFileMissing`,
///   `GenericFailure` otherwise
/// - `Sites` → `InvalidArg` for the library's `invalid_input` (bad input),
///   except invalid builder plugin hints (Rust declarations no JS argument
///   fixes); `GenericFailure` otherwise
/// - `Deploy` → `InvalidArg` for the variant rules but a conflict;
///   `GenericFailure` for a variant conflict (as from `apvm-sites`), a
///   build that does not match its declaration or a confirmation binding
///   added
///
/// [`core_error_code`] refines `err.code` further (the library's codes in
/// PascalCase) where an `Env` is at hand ([`core_js_error`]).
///
/// The full error message (including any chained context) is preserved
/// in the JavaScript `Error.message` property.
pub fn core_error_to_napi(err: apvm_core::Error) -> napi::Error {
    napi::Error::new(core_error_status(&err), core_message(&err))
}

/// The N-API [`Status`] for an [`apvm_core::Error`] — the classification
/// [`core_error_to_napi`] applies, shared with the cache bindings' error codes.
pub fn core_error_status(err: &apvm_core::Error) -> Status {
    match err {
        apvm_core::Error::ProjectNotFound(_) => Status::InvalidArg,
        apvm_core::Error::RepositoryNotFound(_) => Status::InvalidArg,
        // The caller passed an unusable repository path.
        apvm_core::Error::LocalRepo { .. } => Status::InvalidArg,
        apvm_core::Error::PrivateRepoNoToken { .. } => Status::InvalidArg,
        // Fixed by retrying with an approval for the PR's current commit.
        apvm_core::Error::ForkNotApproved { .. } | apvm_core::Error::ForkApprovalStale { .. } => {
            Status::InvalidArg
        }
        // Fixed by retrying with an approval of the local commit.
        apvm_core::Error::LocalRepoNotTrusted { .. }
        | apvm_core::Error::LocalApprovalStale { .. } => Status::InvalidArg,
        // The caller named a repository that is missing or unusable as asked.
        apvm_core::Error::SourceRepoNotFound { .. } | apvm_core::Error::InvalidSourceRepo(_) => {
            Status::InvalidArg
        }
        // Fixed by retrying with an approval of the repository's commit.
        apvm_core::Error::SourceRepoNotTrusted { .. }
        | apvm_core::Error::SourceRepoApprovalStale { .. } => Status::InvalidArg,
        apvm_core::Error::Config(_) => Status::InvalidArg,
        // Without a code: the license file is locked or an I/O error.
        apvm_core::Error::License(inner) if inner.code().is_none() => Status::GenericFailure,
        apvm_core::Error::License(_) => Status::InvalidArg,
        apvm_core::Error::GitHub(_)
        | apvm_core::Error::Git(_)
        // Kept as `Git` was before the variant existed (napi codes unchanged).
        | apvm_core::Error::RefNotFound(_)
        | apvm_core::Error::Build(_)
        | apvm_core::Error::BuildTimedOut { .. }
        | apvm_core::Error::Container { .. }
        | apvm_core::Error::Project(_)
        // Not an argument the caller can fix — it's a host-environment limit —
        // so a generic failure, not InvalidArg.
        | apvm_core::Error::PlatformUnsupported { .. }
        | apvm_core::Error::Io(_)
        | apvm_core::Error::Json(_) => Status::GenericFailure,
        apvm_core::Error::ReleaseNotFound { .. }
        | apvm_core::Error::NoMatchingReleaseAssets { .. } => Status::InvalidArg,
        apvm_core::Error::ReleasesNotAvailable { .. } => Status::InvalidArg,
        // A storage error carries an inner `apvm_storage::Error`; classify it
        // with the same rules a direct storage call would use.
        apvm_core::Error::Storage(inner) => storage_error_status(inner),
        apvm_core::Error::Sites(inner) => sites_status(inner),
        apvm_core::Error::Deploy(inner) => deploy_status(inner),
        apvm_core::Error::Cache(_) => Status::GenericFailure,
        apvm_core::Error::Update(_) => Status::GenericFailure,
        apvm_core::Error::Uninstall(_) => Status::GenericFailure,
        // CLI-only (skill management is not exposed through the bindings),
        // but mapped anyway so the conversion stays total.
        apvm_core::Error::Skill(_) => Status::GenericFailure,
    }
}

/// The N-API [`Status`] of an `apvm-sites` error inside a core error:
/// `InvalidArg` for bad input (`invalid_input`), except invalid builder
/// plugin hints, which are Rust declarations no JS argument fixes;
/// `GenericFailure` otherwise.
fn sites_status(err: &apvm_sites::Error) -> Status {
    let hints = matches!(err, apvm_sites::Error::InvalidHints { .. });
    if err.code() == apvm_sites::Code::InvalidInput && !hints {
        Status::InvalidArg
    } else {
        Status::GenericFailure
    }
}

/// The N-API [`Status`] of a deploy error: `InvalidArg` for the library's
/// `invalid_input` (the variant rules but a conflict); `GenericFailure`
/// otherwise, `variant_conflict` included, as the same code from
/// `apvm-sites` ([`sites_status`]).
fn deploy_status(err: &apvm_core::DeployError) -> Status {
    if err.code() == apvm_sites::Code::InvalidInput.as_str() {
        Status::InvalidArg
    } else {
        Status::GenericFailure
    }
}

/// The JS `err.code` of an [`apvm_core::Error`]: the library's own code
/// for site and deploy errors (PascalCase, plan §11: `PackageInvalid`,
/// `ConfirmationRequired`, `VariantConflict` from either crate,
/// `SshUnreachable`, …; `InvalidArg` for bad input, the other variant rules
/// included), the variant's name for the errors a caller retries with an
/// approval (`ForkNotApproved`, `ForkApprovalStale`, `LocalRepoNotTrusted`,
/// `LocalApprovalStale`, `SourceRepoNotTrusted`, `SourceRepoApprovalStale`:
/// their details are [`core_error_props`]) and for a build stopped at its
/// time limit (`BuildTimedOut`), the core's own code for a build that cannot
/// run in a container (`ContainerUnavailable`, `ContainerFailed`), else the
/// [`core_error_status`] name.
///
/// # Arguments
///
/// * `err` - The core error
pub(crate) fn core_error_code(err: &apvm_core::Error) -> String {
    let status = core_error_status(err);
    match err {
        apvm_core::Error::Sites(_) | apvm_core::Error::Deploy(_)
            if status == Status::InvalidArg =>
        {
            status.as_ref().to_string()
        }
        apvm_core::Error::Sites(apvm_sites::Error::InvalidHints { .. }) => {
            status.as_ref().to_string()
        }
        apvm_core::Error::Sites(inner) => sites_error_code(inner.code()),
        apvm_core::Error::Deploy(inner) => pascal_case(inner.code()),
        apvm_core::Error::ForkNotApproved { .. } => FORK_NOT_APPROVED.to_string(),
        apvm_core::Error::ForkApprovalStale { .. } => FORK_APPROVAL_STALE.to_string(),
        apvm_core::Error::LocalRepoNotTrusted { .. } => LOCAL_REPO_NOT_TRUSTED.to_string(),
        apvm_core::Error::LocalApprovalStale { .. } => LOCAL_APPROVAL_STALE.to_string(),
        apvm_core::Error::SourceRepoNotTrusted { .. } => SOURCE_REPO_NOT_TRUSTED.to_string(),
        apvm_core::Error::SourceRepoApprovalStale { .. } => SOURCE_REPO_APPROVAL_STALE.to_string(),
        apvm_core::Error::BuildTimedOut { .. } => BUILD_TIMED_OUT.to_string(),
        apvm_core::Error::Container { error, .. } => pascal_case(error.code()),
        _ => status.as_ref().to_string(),
    }
}

/// `err.code` of a build or warm stopped at one of its time limits.
pub(crate) const BUILD_TIMED_OUT: &str = "BuildTimedOut";

/// `err.code` of a fork PR the caller did not approve.
pub(crate) const FORK_NOT_APPROVED: &str = "ForkNotApproved";

/// `err.code` of a fork PR approved for another commit than its head.
pub(crate) const FORK_APPROVAL_STALE: &str = "ForkApprovalStale";

/// `err.code` of an untrusted local repository (`repoPath`) the caller did
/// not approve for its commit.
pub(crate) const LOCAL_REPO_NOT_TRUSTED: &str = "LocalRepoNotTrusted";

/// `err.code` of a local repository (`repoPath`) approved for another
/// commit than its ref resolves to now (e.g. `HEAD` moved).
pub(crate) const LOCAL_APPROVAL_STALE: &str = "LocalApprovalStale";

/// `err.code` of a build from another owner's GitHub repository the caller
/// did not approve for its commit.
pub(crate) const SOURCE_REPO_NOT_TRUSTED: &str = "SourceRepoNotTrusted";

/// `err.code` of a build from another GitHub repository approved for
/// another commit than its reference resolves to now.
pub(crate) const SOURCE_REPO_APPROVAL_STALE: &str = "SourceRepoApprovalStale";

/// The JS `err.reason` of a `LocalRepoNotTrusted` error: the reason's
/// variant name in camelCase (pure; exhaustive, so a new reason must be
/// named here).
///
/// - `noOrigin`: no `origin` remote
/// - `foreignOrigin`: `origin` is not a GitHub repository of the project
///   repository's owner (or not a URL form apvm accepts)
/// - `pullRequestCheckout`: a local branch at the built commit tracks a
///   GitHub PR ref (`gh pr checkout` of a fork PR that disallows
///   maintainer edits, fork not already a remote, or by hand), which may
///   come from a fork
/// - `foreignTracking`: a local branch at the built commit tracks a
///   remote other than `origin` that is not a repository of the project
///   repository's owner (e.g. `gh pr checkout` of a fork PR that allows maintainer edits or
///   whose fork is already a remote)
///
/// # Arguments
///
/// * `reason` - Why the repository is untrusted
pub(crate) fn untrusted_reason_code(reason: &apvm_core::git::UntrustedReason) -> &'static str {
    use apvm_core::git::UntrustedReason;
    match reason {
        UntrustedReason::NoOrigin => "noOrigin",
        UntrustedReason::ForeignOrigin { .. } => "foreignOrigin",
        UntrustedReason::PullRequestCheckout { .. } => "pullRequestCheckout",
        UntrustedReason::ForeignTracking { .. } => "foreignTracking",
    }
}

/// The extra JS `Error` properties of an [`apvm_core::Error`]: what a
/// caller needs to retry it, raw (not escaped: they are data, not text to
/// print), `null` when unknown. None for most errors.
///
/// - `ForkNotApproved`: `prNumber`, `headRepo` (`owner/repo`), `headLabel`
///   (`owner:branch`), `commit` (the full SHA `approvedForkCommit` must
///   name).
/// - `ForkApprovalStale`: `prNumber`, `approved` (as the caller gave it),
///   `current` (the PR's head SHA).
/// - `LocalRepoNotTrusted`: `repoPath` (the repository's work-tree root),
///   `origin` (its URL without credentials; `null` without an `origin`),
///   `reason` ([`untrusted_reason_code`]), `commit` (the full SHA
///   `approvedForkCommit` must name).
/// - `LocalApprovalStale`: `repoPath` (the repository's work-tree root),
///   `approved` (as the caller gave it), `current` (the full SHA the ref
///   resolves to now).
/// - `SourceRepoNotTrusted`: `repo` (`owner/repo`), `commit` (the full SHA
///   `approvedForkCommit` must name).
/// - `SourceRepoApprovalStale`: `repo` (`owner/repo`), `approved` (as the
///   caller gave it), `current` (the full SHA the reference resolves to
///   now).
/// - `BuildTimedOut`: `timeoutMs` (the limit it reached), `step` (the name of
///   the step that reached it; `null` for the limit of the whole build).
/// - `ContainerUnavailable`, `ContainerFailed`: `reason` (the core's word for
///   it), `engine` (`docker` or `podman`; `null` when none was asked). Declared
///   in [`JsContainerError`](crate::container::JsContainerError).
///
/// # Arguments
///
/// * `err` - The core error
pub(crate) fn core_error_props(err: &apvm_core::Error) -> ErrorProps {
    match err {
        apvm_core::Error::ForkNotApproved {
            pr,
            head_repo,
            head_label,
            commit,
            ..
        } => vec![
            ("prNumber", ErrorProp::Number(*pr)),
            ("headRepo", ErrorProp::text_or_null(head_repo.as_deref())),
            ("headLabel", ErrorProp::text_or_null(head_label.as_deref())),
            ("commit", ErrorProp::text_or_null(commit.as_deref())),
        ],
        apvm_core::Error::ForkApprovalStale {
            pr,
            approved,
            current,
        } => vec![
            ("prNumber", ErrorProp::Number(*pr)),
            ("approved", ErrorProp::Text(approved.clone())),
            ("current", ErrorProp::text_or_null(current.as_deref())),
        ],
        apvm_core::Error::LocalRepoNotTrusted {
            path,
            origin,
            reason,
            commit,
            ..
        } => vec![
            // The core requires a UTF-8 root, so this is lossless.
            (
                "repoPath",
                ErrorProp::Text(path.to_string_lossy().into_owned()),
            ),
            ("origin", ErrorProp::text_or_null(origin.as_deref())),
            (
                "reason",
                ErrorProp::Text(untrusted_reason_code(reason).to_string()),
            ),
            ("commit", ErrorProp::Text(commit.clone())),
        ],
        apvm_core::Error::LocalApprovalStale {
            path,
            approved,
            current,
        } => vec![
            // The core requires a UTF-8 root, so this is lossless.
            (
                "repoPath",
                ErrorProp::Text(path.to_string_lossy().into_owned()),
            ),
            ("approved", ErrorProp::Text(approved.clone())),
            ("current", ErrorProp::Text(current.clone())),
        ],
        apvm_core::Error::SourceRepoNotTrusted { repo, commit, .. } => vec![
            ("repo", ErrorProp::Text(repo.clone())),
            ("commit", ErrorProp::text_or_null(commit.as_deref())),
        ],
        apvm_core::Error::SourceRepoApprovalStale {
            repo,
            approved,
            current,
        } => vec![
            ("repo", ErrorProp::Text(repo.clone())),
            ("approved", ErrorProp::Text(approved.clone())),
            ("current", ErrorProp::text_or_null(current.as_deref())),
        ],
        apvm_core::Error::BuildTimedOut { limit, step } => vec![
            (
                "timeoutMs",
                // No limit a caller can set comes near the end of `u64`.
                ErrorProp::Number(u64::try_from(limit.as_millis()).unwrap_or(u64::MAX)),
            ),
            ("step", ErrorProp::text_or_null(step.as_deref())),
        ],
        apvm_core::Error::Container { error, .. } => vec![
            ("reason", ErrorProp::Text(error.reason().to_string())),
            (
                "engine",
                ErrorProp::text_or_null(error.engine().map(|engine| engine.name())),
            ),
        ],
        _ => Vec::new(),
    }
}

/// The JS message of a core error (pure): its text, except that the
/// refusal of the project's own repository as `fromRepo`
/// ([`apvm_core::Error::InvalidSourceRepo`]) ends with the napi option
/// instead of the core's CLI advice ([`apvm_core::DROP_FROM_REPO_ADVICE`]).
/// The core's text is left as is (the CLI shows it).
///
/// # Arguments
///
/// * `err` - The core error
pub(crate) fn core_message(err: &apvm_core::Error) -> String {
    let message = err.to_string();
    let apvm_core::Error::InvalidSourceRepo(_) = err else {
        return message;
    };
    // Core builds every `InvalidSourceRepo` text from its own words and
    // trusted or escaped parts, so a caller's input can't forge this
    // exact ending; anything else is left untouched.
    match message.strip_suffix(apvm_core::DROP_FROM_REPO_ADVICE) {
        Some(head) => format!("{head}{DROP_FROM_REPO}"),
        None => message,
    }
}

/// [`apvm_core::DROP_FROM_REPO_ADVICE`] for a napi caller.
const DROP_FROM_REPO: &str = "drop `fromRepo` to build from it";

/// An [`apvm_core::Error`] as a JS `Error` whose `code` is
/// [`core_error_code`], whose message is [`core_message`] and whose other
/// properties are [`core_error_props`].
///
/// # Arguments
///
/// * `env` - The env of the current JS thread
/// * `err` - The core error
pub(crate) fn core_js_error(env: &Env, err: &apvm_core::Error) -> napi::Error {
    js_error_with(
        env,
        &core_error_code(err),
        &core_message(err),
        &core_error_props(err),
    )
}

/// How to approve, through `call`'s options, the code a rejection refused
/// (pure, so it is unit-tested): for a `ForkNotApproved` fork PR or a
/// `LocalRepoNotTrusted` repository, by its commit when known, else only
/// `trustFork` can; for a `ForkApprovalStale` one with a known head, where
/// that commit is; for a `LocalApprovalStale` one, how to approve the
/// commit its ref resolves to now; likewise for `SourceRepoNotTrusted` (by
/// its commit when known, else `trustFork`) and `SourceRepoApprovalStale`
/// (where its known current commit is, else `trustFork`). Static text and
/// `call` only: the core's message already shows the (escaped) details.
///
/// # Arguments
///
/// * `err` - The core error
/// * `call` - The method whose options approve, as the text names it
///   (`build()`, `installBuild()`)
///
/// # Returns
///
/// The text the message ends with; `None` for any other error.
pub(crate) fn approval_hint(err: &apvm_core::Error, call: &str) -> Option<String> {
    match err {
        apvm_core::Error::ForkNotApproved {
            commit: Some(_), ..
        }
        | apvm_core::Error::LocalRepoNotTrusted { .. } => Some(format!(
            ". To build it, retry `{call}` with `approvedForkCommit` set to \
             `err.commit` (this commit only) or `trustFork: true` (any commit)"
        )),
        // The core's message ends "approve its current commit to build it".
        apvm_core::Error::ForkApprovalStale {
            current: Some(_), ..
        } => Some(" (`err.current`)".to_string()),
        apvm_core::Error::LocalApprovalStale { .. } => Some(format!(
            ". To build the new commit, review it and retry `{call}` with \
             `approvedForkCommit` set to `err.current`"
        )),
        apvm_core::Error::ForkNotApproved { commit: None, .. } => Some(format!(
            ". Only `trustFork: true` approves it (in `{call}`)"
        )),
        // The core's message ends "Approve commit <sha> to build it".
        apvm_core::Error::SourceRepoNotTrusted {
            commit: Some(_), ..
        } => Some(format!(
            ": retry `{call}` with `approvedForkCommit` set to `err.commit` \
             (this commit only) or `trustFork: true` (any commit)"
        )),
        // The core's message ends "approve its current commit to build it".
        apvm_core::Error::SourceRepoApprovalStale {
            current: Some(_), ..
        } => Some(" (`err.current`)".to_string()),
        // The core's message ends "only an approval of any commit builds it".
        apvm_core::Error::SourceRepoNotTrusted { commit: None, .. }
        | apvm_core::Error::SourceRepoApprovalStale { current: None, .. } => {
            Some(format!(" (`trustFork: true` in `{call}`)"))
        }
        _ => None,
    }
}

/// The option of `build()` and `warmCache()` that raises the time limit `err`
/// reached (pure): [`named_limit_option`] with [`BUILD_LIMITS`].
///
/// # Arguments
///
/// * `err` - The core error
///
/// # Returns
///
/// `stepTimeoutMs` for a step's limit, `timeoutMs` for the whole build's;
/// `None` for any other error, and for a limit that cannot be raised.
pub(crate) fn limit_option(err: &apvm_core::Error) -> Option<&'static str> {
    named_limit_option(err, &BUILD_LIMITS)
}

/// The option that raises the time limit `err` reached (pure).
///
/// # Arguments
///
/// * `err` - The core error
/// * `names` - What the method that built calls its limit options
///
/// # Returns
///
/// `names.step` for a step's limit, `names.build` for the whole build's;
/// `None` for any other error, and for a limit that cannot be raised.
pub(crate) fn named_limit_option(
    err: &apvm_core::Error,
    names: &LimitNames,
) -> Option<&'static str> {
    let apvm_core::Error::BuildTimedOut { limit, step } = err else {
        return None;
    };
    if limit.as_millis() >= MAX_LIMIT_MS.into() {
        return None;
    }
    Some(match step {
        Some(_) => names.step,
        None => names.build,
    })
}

/// What ends the message of a build stopped at a time limit that an option
/// can raise (pure).
///
/// # Arguments
///
/// * `option` - That option ([`named_limit_option`])
/// * `calls` - The methods that have it, in backticks
pub(crate) fn longer_hint(option: &str, calls: &str) -> String {
    format!(". To give it longer, raise the option `{option}` (milliseconds) of {calls}")
}

/// Classify an [`apvm_storage::Error`] into an N-API [`Status`].
///
/// Validation failures (`InvalidInput`, `SourceFileMissing`) map to
/// `InvalidArg` — the caller can fix them by changing arguments. Everything
/// else (I/O, database, corruption) is a `GenericFailure` the caller can
/// only report or retry.
fn storage_error_status(err: &apvm_storage::Error) -> Status {
    match err {
        apvm_storage::Error::InvalidInput { .. }
        | apvm_storage::Error::SourceFileMissing { .. } => Status::InvalidArg,
        _ => Status::GenericFailure,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::types::INSTALL_LIMITS;

    #[test]
    fn sites_codes_map_to_pascal_case_js_codes() {
        use apvm_sites::Code;
        let cases = [
            (Code::InvalidInput, "InvalidArg"),
            (Code::InventoryInvalid, "InventoryInvalid"),
            (Code::InventoryUnsupported, "InventoryUnsupported"),
            (Code::InventoryReadOnly, "InventoryReadOnly"),
            (Code::InventoryIo, "InventoryIo"),
            (Code::InventoryLocked, "InventoryLocked"),
            (Code::InventoryChanged, "InventoryChanged"),
            (Code::PackageInvalid, "PackageInvalid"),
        ];
        for (code, js) in cases {
            assert_eq!(sites_error_code(code), js, "{code}");
        }
    }

    #[test]
    fn pascal_case_capitalizes_each_word() {
        assert_eq!(pascal_case("inventory_read_only"), "InventoryReadOnly");
        assert_eq!(pascal_case("ssh_missing"), "SshMissing");
        assert_eq!(pascal_case("word"), "Word");
        assert_eq!(pascal_case(""), "");
        assert_eq!(pascal_case("a__b"), "AB");
    }

    /// Errors the caller fixes by changing an argument: a JS `InvalidArg`.
    fn caller_errors() -> Vec<apvm_core::Error> {
        vec![
            apvm_core::Error::ProjectNotFound("nope".to_string()),
            apvm_core::Error::RepositoryNotFound(PathBuf::from("/repo")),
            apvm_core::Error::LocalRepo {
                path: PathBuf::from("/repo"),
                reason: "is a bare repository (no work tree)".to_string(),
            },
            apvm_core::Error::PrivateRepoNoToken {
                repo: "wp-media/backwpup-pro".to_string(),
            },
            apvm_core::Error::Config("bad".to_string()),
            apvm_core::LicenseError::InvalidKey.into(),
            apvm_core::LicenseError::NameHoldsKey.into(),
            apvm_core::LicenseError::KeyTyped {
                argument: "output".to_string(),
            }
            .into(),
            apvm_core::Error::ReleaseNotFound {
                tag: "v9".to_string(),
                repo: "wp-media/backwpup-pro".to_string(),
            },
            apvm_core::Error::NoMatchingReleaseAssets {
                tag: "v9".to_string(),
                repo: "wp-media/backwpup-pro".to_string(),
                available: "a.zip".to_string(),
            },
            apvm_core::Error::ReleasesNotAvailable {
                project: "wp-rocket".to_string(),
                tag: "v9".to_string(),
                unsupported: None,
            },
            apvm_core::Error::Storage(apvm_storage::Error::InvalidInput {
                what: "project",
                value: "Bad/Name".to_string(),
                reason: "not allowed".to_string(),
            }),
            apvm_core::Error::Storage(apvm_storage::Error::SourceFileMissing {
                path: PathBuf::from("/missing.zip"),
            }),
        ]
    }

    /// A fork PR without approval, its details known.
    fn fork_not_approved() -> apvm_core::Error {
        apvm_core::Error::ForkNotApproved {
            pr: 9172,
            head_repo: Some("someone/wp-rocket".to_string()),
            head_label: Some("someone:feature".to_string()),
            commit: Some("c".repeat(40)),
            in_container: false,
        }
    }

    /// A fork PR approved for an older commit, its head known.
    fn fork_approval_stale() -> apvm_core::Error {
        apvm_core::Error::ForkApprovalStale {
            pr: 9172,
            approved: "a".repeat(40),
            current: Some("c".repeat(40)),
        }
    }

    /// Errors fixed by retrying with an approval: status `InvalidArg`, a
    /// code of their own.
    fn approval_errors() -> Vec<(apvm_core::Error, &'static str)> {
        vec![
            (fork_not_approved(), "ForkNotApproved"),
            (
                apvm_core::Error::ForkNotApproved {
                    pr: 9172,
                    head_repo: None,
                    head_label: None,
                    commit: None,
                    in_container: false,
                },
                "ForkNotApproved",
            ),
            (fork_approval_stale(), "ForkApprovalStale"),
            (
                apvm_core::Error::ForkApprovalStale {
                    pr: 9172,
                    approved: "a".repeat(40),
                    current: None,
                },
                "ForkApprovalStale",
            ),
            (local_approval_stale("a".repeat(40)), "LocalApprovalStale"),
        ]
    }

    /// A local repository at `/repo` approved for `approved`, its ref now
    /// at `c…c`.
    fn local_approval_stale(approved: String) -> apvm_core::Error {
        apvm_core::Error::LocalApprovalStale {
            path: PathBuf::from("/repo"),
            approved,
            current: "c".repeat(40),
        }
    }

    /// An untrusted local repository at `/repo` for `reason`, its origin
    /// `origin`.
    fn not_trusted(
        origin: Option<&str>,
        reason: apvm_core::git::UntrustedReason,
    ) -> apvm_core::Error {
        apvm_core::Error::LocalRepoNotTrusted {
            path: PathBuf::from("/repo"),
            origin: origin.map(str::to_string),
            reason: Box::new(reason),
            commit: "c".repeat(40),
            in_container: false,
        }
    }

    /// Every untrusted-repository reason, its error and expected
    /// `err.origin` and `err.reason`.
    fn not_trusted_cases() -> Vec<(apvm_core::Error, ErrorProp, &'static str)> {
        use apvm_core::git::UntrustedReason;
        let ours = "https://github.com/wp-media/wp-rocket";
        let theirs = "https://github.com/someone/wp-rocket";
        let text = |value: &str| ErrorProp::Text(value.to_string());
        vec![
            (
                not_trusted(None, UntrustedReason::NoOrigin),
                ErrorProp::Null,
                "noOrigin",
            ),
            (
                not_trusted(
                    Some(theirs),
                    UntrustedReason::ForeignOrigin {
                        url: theirs.to_string(),
                    },
                ),
                text(theirs),
                "foreignOrigin",
            ),
            (
                not_trusted(
                    Some(ours),
                    UntrustedReason::PullRequestCheckout {
                        branch: "x".to_string(),
                        pr: 7,
                    },
                ),
                text(ours),
                "pullRequestCheckout",
            ),
            (
                not_trusted(
                    Some(ours),
                    UntrustedReason::ForeignTracking {
                        branch: "x".to_string(),
                        remote: "jay".to_string(),
                        url: theirs.to_string(),
                    },
                ),
                text(ours),
                "foreignTracking",
            ),
        ]
    }

    #[test]
    fn approval_errors_are_invalid_arg_with_their_own_code() {
        let local = not_trusted_cases()
            .into_iter()
            .map(|(err, _, _)| (err, "LocalRepoNotTrusted"));
        for (err, code) in approval_errors().into_iter().chain(local) {
            assert_eq!(core_error_status(&err), Status::InvalidArg, "{err}");
            assert_eq!(core_error_code(&err), code, "{err}");
        }
    }

    #[test]
    fn fork_not_approved_carries_what_a_retry_needs() {
        let text = |value: &str| ErrorProp::Text(value.to_string());
        assert_eq!(
            core_error_props(&fork_not_approved()),
            vec![
                ("prNumber", ErrorProp::Number(9172)),
                ("headRepo", text("someone/wp-rocket")),
                ("headLabel", text("someone:feature")),
                ("commit", text(&"c".repeat(40))),
            ]
        );
        let unknown = apvm_core::Error::ForkNotApproved {
            pr: 1,
            head_repo: None,
            head_label: None,
            commit: None,
            in_container: false,
        };
        assert_eq!(
            core_error_props(&unknown),
            vec![
                ("prNumber", ErrorProp::Number(1)),
                ("headRepo", ErrorProp::Null),
                ("headLabel", ErrorProp::Null),
                ("commit", ErrorProp::Null),
            ]
        );
    }

    #[test]
    fn local_repo_not_trusted_carries_what_a_retry_needs() {
        for (err, origin, reason) in not_trusted_cases() {
            assert_eq!(
                core_error_props(&err),
                vec![
                    ("repoPath", ErrorProp::Text("/repo".to_string())),
                    ("origin", origin),
                    ("reason", ErrorProp::Text(reason.to_string())),
                    ("commit", ErrorProp::Text("c".repeat(40))),
                ],
                "{err}"
            );
        }
    }

    #[test]
    fn local_repo_not_trusted_props_are_raw() {
        // Data for the caller, never escaped: the message escapes instead.
        let err = apvm_core::Error::LocalRepoNotTrusted {
            path: PathBuf::from("/re\u{1b}po"),
            origin: Some("https://github.com/x\u{1b}/r".to_string()),
            reason: Box::new(apvm_core::git::UntrustedReason::NoOrigin),
            commit: "abc\u{1b}".to_string(),
            in_container: false,
        };
        let props = core_error_props(&err);
        assert_eq!(props[0].1, ErrorProp::Text("/re\u{1b}po".to_string()));
        assert_eq!(
            props[1].1,
            ErrorProp::Text("https://github.com/x\u{1b}/r".to_string())
        );
        assert_eq!(props[3].1, ErrorProp::Text("abc\u{1b}".to_string()));
        let message = err.to_string();
        assert!(!message.contains('\u{1b}'), "{message}");
    }

    #[test]
    fn local_approval_stale_carries_both_commits_raw() {
        assert_eq!(
            core_error_props(&local_approval_stale("a".repeat(40))),
            vec![
                ("repoPath", ErrorProp::Text("/repo".to_string())),
                ("approved", ErrorProp::Text("a".repeat(40))),
                ("current", ErrorProp::Text("c".repeat(40))),
            ]
        );
        // As given (a prefix, a control character): data, never escaped;
        // the message escapes instead.
        let err = local_approval_stale("abc\u{1b}".to_string());
        assert_eq!(
            core_error_props(&err)[1],
            ("approved", ErrorProp::Text("abc\u{1b}".to_string()))
        );
        let message = err.to_string();
        assert!(!message.contains('\u{1b}'), "{message}");
    }

    /// Errors of a build from another GitHub repository (build-sources C).
    fn source_repo_errors() -> [apvm_core::Error; 4] {
        [
            apvm_core::Error::SourceRepoNotTrusted {
                repo: "someone/wp-rocket".to_string(),
                reference: "pr:1".to_string(),
                commit: Some("c".repeat(40)),
                in_container: false,
            },
            apvm_core::Error::SourceRepoApprovalStale {
                repo: "someone/wp-rocket".to_string(),
                approved: "a".repeat(40),
                current: Some("c".repeat(40)),
            },
            apvm_core::Error::SourceRepoNotFound {
                repo: "someone/nope".to_string(),
            },
            apvm_core::Error::InvalidSourceRepo("bad".to_string()),
        ]
    }

    #[test]
    fn source_repo_errors_are_invalid_arg_and_approvals_have_their_own_code() {
        let codes = [
            "SourceRepoNotTrusted",
            "SourceRepoApprovalStale",
            "InvalidArg",
            "InvalidArg",
        ];
        for (err, code) in source_repo_errors().iter().zip(codes) {
            assert_eq!(core_error_status(err), Status::InvalidArg, "{err}");
            assert_eq!(core_error_code(err), code, "{err}");
        }
    }

    #[test]
    fn source_repo_approval_errors_carry_what_a_retry_needs_raw() {
        let text = |value: &str| ErrorProp::Text(value.to_string());
        let [not_trusted, stale, missing, invalid] = source_repo_errors();
        assert_eq!(
            core_error_props(&not_trusted),
            vec![
                ("repo", text("someone/wp-rocket")),
                ("commit", text(&"c".repeat(40))),
            ]
        );
        assert_eq!(
            core_error_props(&stale),
            vec![
                ("repo", text("someone/wp-rocket")),
                ("approved", text(&"a".repeat(40))),
                ("current", text(&"c".repeat(40))),
            ]
        );
        assert!(core_error_props(&missing).is_empty());
        assert!(core_error_props(&invalid).is_empty());
        // Unknown commits are `null`; values are data, never escaped.
        let unknown = apvm_core::Error::SourceRepoNotTrusted {
            repo: "o/r\u{1b}".to_string(),
            reference: "x".to_string(),
            commit: None,
            in_container: false,
        };
        assert_eq!(
            core_error_props(&unknown),
            vec![("repo", text("o/r\u{1b}")), ("commit", ErrorProp::Null)]
        );
        let unknown = apvm_core::Error::SourceRepoApprovalStale {
            repo: "o/r".to_string(),
            approved: "abc\u{1b}".to_string(),
            current: None,
        };
        assert_eq!(
            core_error_props(&unknown),
            vec![
                ("repo", text("o/r")),
                ("approved", text("abc\u{1b}")),
                ("current", ErrorProp::Null),
            ]
        );
    }

    #[test]
    fn untrusted_reasons_have_distinct_camel_case_codes() {
        let codes: Vec<_> = not_trusted_cases()
            .into_iter()
            .map(|(_, _, reason)| reason)
            .collect();
        let unique: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(unique.len(), codes.len());
        for code in codes {
            assert!(code.chars().next().is_some_and(|c| c.is_ascii_lowercase()));
            assert!(code.chars().all(|c| c.is_ascii_alphabetic()), "{code}");
        }
    }

    #[test]
    fn fork_approval_stale_carries_both_commits() {
        assert_eq!(
            core_error_props(&fork_approval_stale()),
            vec![
                ("prNumber", ErrorProp::Number(9172)),
                ("approved", ErrorProp::Text("a".repeat(40))),
                ("current", ErrorProp::Text("c".repeat(40))),
            ]
        );
        // Raw, as given: data for the caller, never escaped or shortened.
        let stale = apvm_core::Error::ForkApprovalStale {
            pr: 2,
            approved: "abc\u{1b}".to_string(),
            current: None,
        };
        assert_eq!(
            core_error_props(&stale),
            vec![
                ("prNumber", ErrorProp::Number(2)),
                ("approved", ErrorProp::Text("abc\u{1b}".to_string())),
                ("current", ErrorProp::Null),
            ]
        );
    }

    #[test]
    fn other_errors_have_no_extra_properties() {
        for err in caller_errors().iter().chain(&environment_errors()) {
            assert!(core_error_props(err).is_empty(), "{err}");
        }
    }

    #[test]
    fn text_or_null_maps_unknown_to_null() {
        assert_eq!(ErrorProp::text_or_null(None), ErrorProp::Null);
        assert_eq!(
            ErrorProp::text_or_null(Some("")),
            ErrorProp::Text(String::new())
        );
    }

    /// Errors only reportable or retryable: a JS `GenericFailure`.
    /// (`GitHub` and `Json` wrap foreign error types this crate cannot build.)
    fn environment_errors() -> Vec<apvm_core::Error> {
        vec![
            apvm_core::LicenseError::Locked {
                path: PathBuf::from("licenses.json"),
                waited: std::time::Duration::from_secs(10),
            }
            .into(),
            apvm_core::Error::Git("clone failed".to_string()),
            apvm_core::Error::RefNotFound("Branch 'x' not found".to_string()),
            apvm_core::Error::Build("step failed".to_string()),
            apvm_core::Error::Project("x".to_string()),
            apvm_core::Error::PlatformUnsupported {
                project: "imagify".to_string(),
                platform: "windows".to_string(),
                reason: "needs bash".to_string(),
            },
            apvm_core::Error::Io(io::Error::other("disk")),
            apvm_core::Error::Storage(apvm_storage::Error::Data {
                details: "bad row".to_string(),
            }),
            apvm_core::Error::Cache("x".to_string()),
            apvm_core::Error::Update("x".to_string()),
            apvm_core::Error::Uninstall("x".to_string()),
            apvm_core::Error::Skill("x".to_string()),
            invalid_hints(),
        ]
    }

    /// The error invalid builder declarations produce: a family with one
    /// slug.
    fn invalid_hints() -> apvm_core::Error {
        let project = apvm_core::ProjectHints {
            name: "solo".to_string(),
            plugins: vec![apvm_core::PluginHint {
                slug: "solo".to_string(),
                variants: Vec::new(),
            }],
            family: Some(apvm_core::FamilyTraits {
                conflicts_when_active: true,
                shared_data: true,
            }),
        };
        match apvm_core::PluginHints::new(vec![project]) {
            Ok(_) => panic!("a one-slug family must be refused"),
            Err(err) => apvm_core::Error::Sites(err),
        }
    }

    #[test]
    fn caller_fixable_errors_are_invalid_arg() {
        for err in caller_errors() {
            assert_eq!(core_error_status(&err), Status::InvalidArg, "{err}");
        }
    }

    #[test]
    fn environment_errors_are_generic_failures() {
        for err in environment_errors() {
            assert_eq!(core_error_status(&err), Status::GenericFailure, "{err}");
        }
    }

    /// Every reason there is no container build, with the engine it is about.
    pub(crate) fn container_errors() -> Vec<(apvm_core::container::Error, Option<&'static str>)> {
        use apvm_core::container::shown::Shown;
        use apvm_core::container::{Error, Kind, Php};
        let detail = || Shown::text("said");
        let docker = Kind::Docker;
        vec![
            (Error::InsideContainer, None),
            (Error::NoEngine { wanted: None }, None),
            (
                Error::NoEngine {
                    wanted: Some(Kind::Podman),
                },
                Some("podman"),
            ),
            (
                Error::NotRunning {
                    engine: Kind::Podman,
                    detail: detail(),
                },
                Some("podman"),
            ),
            (Error::NoPermission { detail: detail() }, Some("docker")),
            (Error::NotDocker { server: None }, Some("docker")),
            (Error::TooOld { version: detail() }, Some("podman")),
            (
                Error::Image {
                    engine: docker,
                    php: Php::V7_4,
                    detail: detail(),
                    cause: apvm_core::container::error::ImageCause::Other,
                },
                Some("docker"),
            ),
            (
                Error::Start {
                    engine: docker,
                    detail: detail(),
                },
                Some("docker"),
            ),
            (
                Error::HostMounts {
                    engine: docker,
                    paths: vec![detail()],
                },
                Some("docker"),
            ),
            (
                Error::DiskFull {
                    engine: docker,
                    before: None,
                },
                Some("docker"),
            ),
            (
                Error::Died {
                    engine: docker,
                    step: detail(),
                    killed: true,
                    limited: true,
                },
                Some("docker"),
            ),
            (
                Error::CutOff {
                    engine: docker,
                    step: detail(),
                },
                Some("docker"),
            ),
            (
                Error::PhpUnknown {
                    plugin: detail(),
                    needs: (9, 0),
                },
                None,
            ),
            (
                Error::BadResult {
                    engine: docker,
                    why: detail(),
                },
                Some("docker"),
            ),
            (Error::NotSupported { plugin: detail() }, None),
        ]
    }

    /// Fails to compile for a reason this crate does not know: add it here, to
    /// [`container_errors`], and to what that test and `container_upkeep.rs`
    /// say is missing.
    fn is_declared(error: &apvm_core::container::Error) -> bool {
        use apvm_core::container::Error;
        match error {
            // Only the CLI's config file can name such an engine
            Error::UnknownEngine => false,
            Error::InsideContainer
            | Error::NoEngine { .. }
            | Error::NotRunning { .. }
            | Error::NoPermission { .. }
            | Error::NotDocker { .. }
            | Error::TooOld { .. }
            | Error::Image { .. }
            | Error::Start { .. }
            | Error::HostMounts { .. }
            | Error::DiskFull { .. }
            | Error::Died { .. }
            | Error::CutOff { .. }
            | Error::PhpUnknown { .. }
            | Error::BadResult { .. }
            | Error::NotSupported { .. } => true,
        }
    }

    #[test]
    fn a_container_error_has_a_code_a_reason_and_its_engine() {
        // The reasons a caller sees are a contract: written out, by code.
        const UNAVAILABLE: [&str; 6] = [
            "insideContainer",
            "noEngine",
            "notRunning",
            "noPermission",
            "notDocker",
            "tooOld",
        ];
        const FAILED: [&str; 9] = [
            "image",
            "start",
            "hostMounts",
            "diskFull",
            "died",
            "cutOff",
            "phpUnknown",
            "badResult",
            "notSupported",
        ];
        let declared: Vec<_> = UNAVAILABLE
            .iter()
            .chain(&FAILED)
            .map(|reason| format!("'{reason}'"))
            .collect();
        let source = include_str!("container.rs");
        assert!(
            source.contains(&format!("ts_type = \"{}\"", declared.join(" | "))),
            "JsContainerError declares other reasons"
        );

        let mut seen = Vec::new();
        for (error, engine) in container_errors() {
            assert!(is_declared(&error), "{error:?}");
            for untrusted in [false, true] {
                let err = apvm_core::Error::Container {
                    error: Box::new(error.clone()),
                    untrusted,
                };
                let reason = error.reason();
                let code = match UNAVAILABLE.contains(&reason) {
                    true => "ContainerUnavailable",
                    false => "ContainerFailed",
                };
                assert_eq!(core_error_code(&err), code, "{reason}");
                assert_eq!(core_error_status(&err), Status::GenericFailure);
                let engine = ErrorProp::text_or_null(engine);
                let reason = ErrorProp::Text(reason.to_string());
                let props = vec![("reason", reason), ("engine", engine)];
                assert_eq!(core_error_props(&err), props);
                // Its text is the core's: no option, no advice
                assert_eq!(core_message(&err), error.to_string());
            }
            seen.push(error.reason());
        }
        seen.dedup();
        assert_eq!(seen, [&UNAVAILABLE[..], &FAILED].concat());
    }

    /// A sites error of each kind the mapping tells apart: bad input, an
    /// invalid package, an invalid inventory.
    fn sites_errors() -> [apvm_sites::Error; 3] {
        let invalid = match apvm_sites::wp::Slug::new("") {
            Err(err) => err,
            Ok(_) => panic!("an empty slug must be refused"),
        };
        let hints = apvm_sites::PluginHints::default();
        let package = match apvm_sites::PluginPackage::inspect("/missing/plugin.zip", &hints) {
            Err(err) => err,
            Ok(_) => panic!("a missing zip must be refused"),
        };
        let inventory = match apvm_sites::Inventory::from_json("{") {
            Err(err) => err,
            Ok(_) => panic!("broken JSON must be refused"),
        };
        [invalid, package, inventory]
    }

    /// One deploy error per code.
    fn deploy_errors() -> Vec<apvm_core::DeployError> {
        use apvm_core::DeployError;
        vec![
            DeployError::NotInstallable {
                project: "bare".into(),
            },
            DeployError::VariantsRequired {
                project: "backwpup".into(),
                available: vec!["free".into(), "pro-en".into()],
            },
            DeployError::UnknownVariant {
                project: "backwpup".into(),
                variant: "pro".into(),
                available: Vec::new(),
            },
            DeployError::DuplicateVariant {
                variant: "free".into(),
            },
            DeployError::VariantConflict {
                slug: "backwpup-pro".into(),
                variants: vec!["pro-de".into(), "pro-en".into()],
            },
            DeployError::MissingPackage { what: "x".into() },
            DeployError::AmbiguousPackage {
                what: "x".into(),
                count: 2,
            },
            DeployError::SlugMismatch {
                what: "x".into(),
                declared: "a".into(),
                found: "b".into(),
            },
            DeployError::ConfirmationRequired {
                reasons: Vec::new(),
            },
        ]
    }

    #[test]
    fn deploy_errors_map_by_code() {
        // A variant conflict is `VariantConflict` whichever crate finds it
        // (it was `InvalidArg` before the manager's decision on P8.5's audit).
        let expected = [
            "InvalidArg",
            "InvalidArg",
            "InvalidArg",
            "InvalidArg",
            "VariantConflict",
            "PackageInvalid",
            "PackageInvalid",
            "PackageInvalid",
            "ConfirmationRequired",
        ];
        for (err, code) in deploy_errors().into_iter().zip(expected) {
            let err = apvm_core::Error::Deploy(err);
            let status = if code == "InvalidArg" {
                Status::InvalidArg
            } else {
                Status::GenericFailure
            };
            assert_eq!(core_error_status(&err), status, "{err}");
            assert_eq!(core_error_code(&err), code, "{err}");
        }
        let conflict = sites_error_code(apvm_sites::Code::VariantConflict);
        assert_eq!(conflict, "VariantConflict");
    }

    #[test]
    fn sites_errors_map_by_code() {
        let expected = [
            (Status::InvalidArg, "InvalidArg"),
            (Status::GenericFailure, "PackageInvalid"),
            (Status::GenericFailure, "InventoryInvalid"),
        ];
        for (err, (status, code)) in sites_errors().into_iter().zip(expected) {
            let err = apvm_core::Error::Sites(err);
            assert_eq!(core_error_status(&err), status, "{err}");
            assert_eq!(core_error_code(&err), code, "{err}");
        }
        // Builder declarations are no argument: never `InvalidArg`, though
        // the library files them under `invalid_input`.
        let hints = invalid_hints();
        assert_eq!(core_error_status(&hints), Status::GenericFailure);
        assert_eq!(core_error_code(&hints), "GenericFailure");
    }

    #[test]
    fn other_core_errors_keep_their_status_name_as_code() {
        for err in caller_errors() {
            assert_eq!(core_error_code(&err), "InvalidArg", "{err}");
        }
        for err in environment_errors() {
            assert_eq!(core_error_code(&err), "GenericFailure", "{err}");
        }
    }

    #[test]
    fn a_timed_out_build_is_a_generic_failure_with_its_own_code() {
        for step in [None, Some("clone".to_string())] {
            let err = apvm_core::Error::BuildTimedOut {
                limit: std::time::Duration::from_secs(1),
                step,
            };
            assert_eq!(core_error_status(&err), Status::GenericFailure);
            assert_eq!(core_error_code(&err), "BuildTimedOut");
        }
    }

    /// A build stopped at `limit`, in `step` or as a whole.
    fn timed_out(limit: Duration, step: Option<&str>) -> apvm_core::Error {
        apvm_core::Error::BuildTimedOut {
            limit,
            step: step.map(str::to_string),
        }
    }

    #[test]
    fn a_timed_out_build_carries_its_limit_and_step() {
        assert_eq!(
            core_error_props(&timed_out(
                Duration::from_millis(1_500),
                Some("npm ci\u{1b}")
            )),
            vec![
                ("timeoutMs", ErrorProp::Number(1_500)),
                // Data, not text to print: never escaped.
                ("step", ErrorProp::Text("npm ci\u{1b}".to_string())),
            ]
        );
        assert_eq!(
            core_error_props(&timed_out(Duration::from_secs(3_600), None)),
            vec![
                ("timeoutMs", ErrorProp::Number(3_600_000)),
                ("step", ErrorProp::Null),
            ]
        );
    }

    #[test]
    fn a_limit_is_raised_by_its_own_option_up_to_the_maximum() {
        let maximum = Duration::from_millis(MAX_LIMIT_MS.into());
        let below = maximum - Duration::from_millis(1);
        assert_eq!(limit_option(&timed_out(below, None)), Some("timeoutMs"));
        let step = Some("clone");
        assert_eq!(limit_option(&timed_out(below, step)), Some("stepTimeoutMs"));
        assert_eq!(limit_option(&timed_out(maximum, None)), None);
        assert_eq!(limit_option(&timed_out(maximum, step)), None);
        assert_eq!(limit_option(&apvm_core::Error::Build("x".into())), None);
    }

    #[test]
    fn an_installs_limit_is_raised_by_the_options_of_installs() {
        let maximum = Duration::from_millis(MAX_LIMIT_MS.into());
        let below = maximum - Duration::from_millis(1);
        let option = |err: &apvm_core::Error| named_limit_option(err, &INSTALL_LIMITS);
        assert_eq!(option(&timed_out(below, None)), Some("buildTimeoutMs"));
        let step = Some("clone");
        assert_eq!(option(&timed_out(below, step)), Some("buildStepTimeoutMs"));
        assert_eq!(option(&timed_out(maximum, None)), None);
        assert_eq!(option(&timed_out(maximum, step)), None);
        assert_eq!(option(&apvm_core::Error::Build("x".into())), None);
    }

    #[test]
    fn storage_errors_follow_the_direct_storage_rules() {
        // A wrapped storage error is classified as the storage call would be,
        // not blanket-mapped from the `Storage` wrapper.
        let wrapped = |inner| core_error_status(&apvm_core::Error::Storage(inner));
        assert_eq!(
            wrapped(apvm_storage::Error::SourceFileMissing {
                path: PathBuf::from("/a")
            }),
            Status::InvalidArg
        );
        assert_eq!(
            wrapped(apvm_storage::Error::DatabaseInUse {
                path: PathBuf::from("/c/apvm.db")
            }),
            Status::GenericFailure
        );
    }

    #[test]
    fn a_core_message_names_from_repo_as_the_napi_option() {
        let own = apvm_core::Error::InvalidSourceRepo(format!(
            "Repository 'o/r' is the imagify project's own repository: {}",
            apvm_core::DROP_FROM_REPO_ADVICE
        ));
        assert_eq!(
            core_message(&own),
            "Repository 'o/r' is the imagify project's own repository: drop `fromRepo` to \
             build from it"
        );
        // Only that exact ending of that variant is rewritten.
        let other = apvm_core::Error::InvalidSourceRepo("A build takes one source".to_string());
        assert_eq!(core_message(&other), other.to_string());
        let inside = apvm_core::Error::InvalidSourceRepo(format!(
            "{} and more",
            apvm_core::DROP_FROM_REPO_ADVICE
        ));
        assert_eq!(core_message(&inside), inside.to_string());
        let git = apvm_core::Error::Git(apvm_core::DROP_FROM_REPO_ADVICE.to_string());
        assert_eq!(core_message(&git), git.to_string());
    }

    #[test]
    fn an_approval_hint_names_the_call_whose_options_approve() {
        let sha = "c".repeat(40);
        let untrusted = apvm_core::Error::LocalRepoNotTrusted {
            path: PathBuf::from("/repo"),
            origin: None,
            reason: Box::new(apvm_core::git::UntrustedReason::NoOrigin),
            commit: sha.clone(),
            in_container: false,
        };
        let local_stale = apvm_core::Error::LocalApprovalStale {
            path: PathBuf::from("/repo"),
            approved: "a".repeat(40),
            current: sha.clone(),
        };
        let fork = |commit: Option<String>| apvm_core::Error::ForkNotApproved {
            pr: 7,
            head_repo: None,
            head_label: None,
            commit,
            in_container: false,
        };
        let stale = |current: Option<String>| apvm_core::Error::ForkApprovalStale {
            pr: 7,
            approved: "a".repeat(40),
            current,
        };
        for call in ["build()", "installBuild()"] {
            let retry = format!(
                ". To build it, retry `{call}` with `approvedForkCommit` set to `err.commit` \
                 (this commit only) or `trustFork: true` (any commit)"
            );
            assert_eq!(
                approval_hint(&fork(Some(sha.clone())), call),
                Some(retry.clone())
            );
            assert_eq!(approval_hint(&untrusted, call), Some(retry));
            assert_eq!(
                approval_hint(&fork(None), call),
                Some(format!(
                    ". Only `trustFork: true` approves it (in `{call}`)"
                ))
            );
            assert_eq!(
                approval_hint(&local_stale, call),
                Some(format!(
                    ". To build the new commit, review it and retry `{call}` with \
                     `approvedForkCommit` set to `err.current`"
                ))
            );
            assert_eq!(
                approval_hint(&stale(Some(sha.clone())), call),
                Some(" (`err.current`)".to_string())
            );
            let source = |commit: Option<String>| apvm_core::Error::SourceRepoNotTrusted {
                repo: "someone/wp-rocket".into(),
                reference: "pr:1".into(),
                commit,
                in_container: false,
            };
            let source_stale =
                |current: Option<String>| apvm_core::Error::SourceRepoApprovalStale {
                    repo: "someone/wp-rocket".into(),
                    approved: "a".repeat(40),
                    current,
                };
            assert_eq!(
                approval_hint(&source(Some(sha.clone())), call),
                Some(format!(
                    ": retry `{call}` with `approvedForkCommit` set to `err.commit` \
                     (this commit only) or `trustFork: true` (any commit)"
                ))
            );
            assert_eq!(
                approval_hint(&source_stale(Some(sha.clone())), call),
                Some(" (`err.current`)".to_string())
            );
            let any = Some(format!(" (`trustFork: true` in `{call}`)"));
            assert_eq!(approval_hint(&source(None), call), any);
            assert_eq!(approval_hint(&source_stale(None), call), any);
            // No current commit to point at; other errors need no approval.
            assert_eq!(approval_hint(&stale(None), call), None);
            assert_eq!(
                approval_hint(&apvm_core::Error::Build("broke".into()), call),
                None
            );
        }
    }
}
