//! The `--json` answer of `apvm build`.
//!
//! The run is the text output's own ([`BuildArgs::run`]), its text on
//! stderr. What it tells that no field holds is kept as notices
//! ([`BuildNotes`]); what it delivered is the document: [`Built`], the part
//! any build has, with this command's own fields around it.
//!
//! Names, versions and paths are raw, as JSON escapes them; the reference's
//! description, the notices and an error's message are sentences, as the text
//! output has them.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;

use apvm_core::build::BuildResult;
use apvm_core::build::plugins::{Builder, VersionOverride};
use apvm_core::build::progress::BuildEvent;
use apvm_core::deploy::BUILD_FAILED;
use apvm_core::git::RefSource;
use apvm_core::{
    Apvm, ArtifactOrigin, BuildOutput, ContainerOrigin, Error, ForkInfo, LocalOrigin,
    ProducedArtifact, ResolvedRef,
};

use super::approval::{Ask, BUILD_LIMITS, raise_advice};
use super::{BuildArgs, BuildFailure, BuildSetup, SourceArgs, View, reference_line};
use crate::commands::inventory::{Console, Failure, HINT, Note};
use crate::commands::json::Reply;

/// Kind of a warning of the build or of its cache.
const BUILD: &str = "build";

/// Kind of the reference that was resolved, when no build finished.
const REFERENCE: &str = "reference";

/// What a build tells that its document has no field for, in order, each
/// once. Clones share it: the build's reporter fills it while the command
/// keeps it, so nothing is lost when the build fails.
#[derive(Clone, Default)]
pub struct BuildNotes(Arc<Mutex<Vec<Note>>>);

impl BuildNotes {
    /// The notes. A panic while they were held leaves a whole list, so a
    /// poisoned lock is no reason to lose them.
    fn list(&self) -> MutexGuard<'_, Vec<Note>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep a note, unless it is kept already: an attempt that follows an
    /// approval repeats what the first one told.
    ///
    /// # Arguments
    ///
    /// * `kind` - The notice's stable kind
    /// * `message` - What it says
    pub fn add(&self, kind: &'static str, message: &str) {
        let note = Note {
            kind,
            message: message.to_string(),
        };
        let mut list = self.list();
        if !list.contains(&note) {
            list.push(note);
        }
    }

    /// Keep what `event` tells, if anything: a warning, or the reference the
    /// build resolved, as the `Reference:` line has it.
    ///
    /// # Arguments
    ///
    /// * `event` - The build's event
    /// * `suffix` - What follows the reference
    ///   ([`super::reference_suffix`])
    pub fn keep(&self, event: &BuildEvent, suffix: &str) {
        match event {
            BuildEvent::Warning(message) => self.add(BUILD, message),
            BuildEvent::ReferenceResolved { resolved } => {
                self.add(REFERENCE, &format!("{}{suffix}", reference_line(resolved)));
            }
            _ => {}
        }
    }

    /// The messages kept so far with one of `kinds`, in order; they stay kept.
    ///
    /// # Arguments
    ///
    /// * `kinds` - The notices' stable kinds
    pub fn messages(&self, kinds: &[&str]) -> Vec<String> {
        let list = self.list();
        let of_kind = list.iter().filter(|note| kinds.contains(&note.kind));
        of_kind.map(|note| note.message.clone()).collect()
    }

    /// Take the notices of the document. The reference is one only when no
    /// build finished: else a field has it.
    ///
    /// # Arguments
    ///
    /// * `finished` - Whether the build finished
    pub fn take(&self, finished: bool) -> Vec<Note> {
        std::mem::take(&mut *self.list())
            .into_iter()
            .filter(|note| !(finished && note.kind == REFERENCE))
            .collect()
    }
}

/// The document.
#[derive(Serialize)]
struct Document {
    /// `build` or `warm_cache`.
    operation: &'static str,
    /// What was built.
    #[serde(flatten)]
    built: Built,
    /// Where the artifacts were delivered; `null` for a warm.
    output_dir: Option<String>,
}

/// A build that finished: what every document that has one shows.
#[derive(Debug, Serialize)]
pub struct Built {
    /// The plugin.
    plugin: String,
    /// What was asked for, and what it is.
    reference: Reference,
    /// The commit built; `null` for a release.
    commit: Option<String>,
    /// Its first characters; `null` for a release.
    commit_short: Option<String>,
    /// The branch, or a label when none was built (`tag/v1.0`).
    branch: String,
    /// The version of the artifacts.
    version: String,
    /// What `--ver` rewrote in the source; `null` when nothing was.
    version_override: Option<Override>,
    /// The variants delivered; none for a plugin without variants.
    variants: Vec<String>,
    /// The files delivered.
    artifacts: Vec<Artifact>,
    /// The local repository built; `null` without `--repo`.
    local: Option<Local>,
    /// The other GitHub repository built, `owner/repo`; `null` without
    /// `--from-repo`.
    from_repo: Option<String>,
    /// The name of the license in the zip; `null` without one.
    license: Option<String>,
    /// The container it was built in; `null` for a build on the system and a
    /// release.
    container: Option<Container>,
}

/// The container that files were built in. Both are `null` when all of them
/// came from the cache, which only knows that there was one; else they are
/// about the files built now.
#[derive(Debug, Serialize)]
struct Container {
    /// The PHP in it (`7.4`).
    php: Option<String>,
    /// The engine that ran it: `docker` or `podman`.
    engine: Option<&'static str>,
}

/// A resolved git reference.
#[derive(Debug, Serialize)]
struct Reference {
    /// As typed, trimmed and without the `#` of `#123`.
    input: String,
    /// What it is.
    kind: ReferenceKind,
    /// The pull request's number, or the name, tag or SHA.
    value: String,
    /// The same as a sentence, without the commit (`PR #12 (branch: x)`).
    description: String,
    /// Where a fork's pull request comes from; `null` for any other.
    fork: Option<Fork>,
}

/// What a git reference is.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReferenceKind {
    /// A pull request.
    PullRequest,
    /// A branch.
    Branch,
    /// A tag.
    Tag,
    /// A commit.
    Commit,
    /// A GitHub release.
    Release,
}

/// The fork of a pull request.
#[derive(Debug, Serialize)]
struct Fork {
    /// `owner/repo`; `null` when it was deleted.
    head_repo: Option<String>,
    /// `owner:branch`, when known.
    head_label: Option<String>,
    /// Whether it is of the owner of the plugin's repository.
    trusted_owner: bool,
}

/// A version rewritten in the source.
#[derive(Debug, Serialize)]
struct Override {
    /// The file rewritten.
    file: String,
    /// The version it had.
    from: String,
    /// The version it has now.
    to: String,
    /// What was rewritten in it.
    sites: Vec<String>,
}

/// A file delivered.
#[derive(Debug, Serialize)]
struct Artifact {
    /// Its variant; `null` for a plugin without variants.
    variant: Option<String>,
    /// Its name.
    filename: String,
    /// Where it is; `null` for a temporary file, already removed.
    path: Option<String>,
    /// Its size in bytes.
    size: u64,
    /// Where it came from.
    origin: Origin,
}

/// Where a file came from.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    /// Built now.
    Built,
    /// An earlier build, or release, in the cache.
    Cache,
    /// A release's asset, downloaded now.
    Downloaded,
}

/// A local repository.
#[derive(Debug, Serialize)]
pub struct Local {
    /// Its root.
    repo_dir: String,
    /// Whether changes that were not committed were built too.
    uncommitted: bool,
}

impl Built {
    /// The view of `output`, a build of `plugin`. It names every field of
    /// the core's output: one added there does not compile until it is dealt
    /// with here.
    ///
    /// # Arguments
    ///
    /// * `plugin` - The plugin
    /// * `output` - What the build delivered
    /// * `is_kept` - Whether the file at a path stays there; the paths of
    ///   temporary ones (an install's, a warm's that was not cached) are
    ///   left out
    pub fn new(plugin: &str, output: &BuildOutput, is_kept: impl Fn(&Path) -> bool) -> Self {
        let BuildOutput {
            result,
            resolved_ref,
            commit,
            commit_short,
            branch,
            version_override,
            local,
            from_repo,
            license,
            container,
        } = output;
        let BuildResult {
            artifacts,
            // Of a build that is over: a directory already removed.
            build_dir: _,
            version,
            variants_built,
        } = result;
        // For a release the core has labels here (`release-v1.0`), not SHAs.
        let is_release = matches!(resolved_ref.source, RefSource::Release(_));
        let sha = |text: &String| (!is_release).then(|| text.clone());
        Self {
            plugin: plugin.to_string(),
            reference: resolved_ref.into(),
            commit: sha(commit),
            commit_short: sha(commit_short),
            branch: branch.clone(),
            version: version.clone(),
            version_override: version_override.as_ref().map(Override::from),
            variants: variants_built.clone(),
            artifacts: artifacts
                .iter()
                .map(|artifact| Artifact::new(artifact, is_kept(&artifact.path)))
                .collect(),
            local: local.as_ref().map(Local::from),
            from_repo: from_repo.clone(),
            license: license.clone(),
            container: container.as_ref().map(Container::from),
        }
    }
}

impl From<&ContainerOrigin> for Container {
    /// The view of `origin`.
    fn from(origin: &ContainerOrigin) -> Self {
        let ContainerOrigin { php, engine } = origin;
        Self {
            php: php.map(|php| php.to_string()),
            engine: engine.map(|engine| engine.name()),
        }
    }
}

impl From<&ResolvedRef> for Reference {
    /// The view of `resolved`; its commit is the build's.
    fn from(resolved: &ResolvedRef) -> Self {
        let (kind, value) = match &resolved.source {
            RefSource::PullRequest(number) => (ReferenceKind::PullRequest, number.to_string()),
            RefSource::Branch(name) => (ReferenceKind::Branch, name.clone()),
            RefSource::Tag(tag) => (ReferenceKind::Tag, tag.clone()),
            RefSource::Commit(sha) => (ReferenceKind::Commit, sha.clone()),
            RefSource::Release(tag) => (ReferenceKind::Release, tag.clone()),
        };
        Self {
            input: resolved.input.clone(),
            kind,
            value,
            description: resolved.detailed_description(),
            fork: resolved.fork.as_ref().map(Fork::from),
        }
    }
}

impl From<&ForkInfo> for Fork {
    /// The view of `fork`.
    fn from(fork: &ForkInfo) -> Self {
        let ForkInfo {
            head_repo,
            head_label,
            trusted_owner,
        } = fork;
        Self {
            head_repo: head_repo.clone(),
            head_label: head_label.clone(),
            trusted_owner: *trusted_owner,
        }
    }
}

impl From<&VersionOverride> for Override {
    /// The view of `applied`.
    fn from(applied: &VersionOverride) -> Self {
        let VersionOverride {
            file,
            from,
            to,
            sites,
        } = applied;
        Self {
            file: file.clone(),
            from: from.clone(),
            to: to.clone(),
            sites: sites.clone(),
        }
    }
}

impl Artifact {
    /// The view of `artifact`, with its path when it is `kept`.
    fn new(artifact: &ProducedArtifact, kept: bool) -> Self {
        let ProducedArtifact {
            variant_id,
            path,
            filename,
            size,
            origin,
        } = artifact;
        Self {
            variant: variant_id.clone(),
            filename: filename.clone(),
            path: kept.then(|| shown(path)),
            size: *size,
            origin: match origin {
                ArtifactOrigin::Built => Origin::Built,
                ArtifactOrigin::Cache => Origin::Cache,
                ArtifactOrigin::Downloaded => Origin::Downloaded,
            },
        }
    }
}

impl From<&LocalOrigin> for Local {
    /// The view of `origin`.
    fn from(origin: &LocalOrigin) -> Self {
        let LocalOrigin {
            repo_dir,
            uncommitted,
        } = origin;
        Self {
            repo_dir: shown(repo_dir),
            uncommitted: *uncommitted,
        }
    }
}

/// The document of a finished run.
///
/// # Arguments
///
/// * `args` - The command
/// * `output_dir` - The directory the artifacts were delivered to (unused
///   for a warm)
/// * `cache_dir` - The cache's directory: where a warm leaves its files
/// * `output` - What the build delivered
fn document(
    args: &BuildArgs,
    output_dir: &Path,
    cache_dir: &Path,
    output: &BuildOutput,
) -> Document {
    let is_kept = |path: &Path| !args.warm_cache || super::is_cached(path, cache_dir);
    Document {
        operation: if args.warm_cache {
            "warm_cache"
        } else {
            "build"
        },
        built: Built::new(&args.plugin, output, is_kept),
        output_dir: (!args.warm_cache).then(|| shown(output_dir)),
    }
}

/// The `--json` answer of `apvm build`: runs it, with everything but the
/// document on stderr. The notices are on `console` once it returns, also
/// when the build failed.
///
/// # Arguments
///
/// * `args` - The command
/// * `apvm` - The apvm instance
/// * `setup` - The license file and the container settings
/// * `verbose` - `--verbose`
/// * `all_terminals` - Whether stdin, stdout and stderr are all terminals
/// * `ask` - Asks whether untrusted code may be built
/// * `console` - The run's console
///
/// # Errors
///
/// Those of [`failed`].
pub(super) async fn reply(
    args: &BuildArgs,
    apvm: &Apvm,
    setup: BuildSetup<'_>,
    verbose: bool,
    all_terminals: bool,
    ask: Ask<'_>,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let notes = BuildNotes::default();
    let view = View {
        verbose,
        notes: Some(notes.clone()),
        all_terminals,
    };
    let result = args.run(apvm, setup, &view, ask).await;
    if let Ok((_, output)) = &result {
        view.warn_of_key(output);
    }
    console.notices.extend(notes.take(result.is_ok()));
    match result {
        Ok((job, output)) => {
            let cache_dir = &apvm.config.cache_dir;
            Reply::document(&document(args, &job.output_dir, cache_dir, &output), Ok(()))
        }
        Err(failure) => {
            let builder = apvm.registry.get(&args.plugin).ok();
            let builder = builder.map(|project| project.builder.as_ref());
            Err(failed(&args.source, builder, failure, console))
        }
    }
}

/// The failure of a build. The option that raises the time limit it reached is
/// told too, as a hint; the text output has that in the error. What helps when
/// there was no container is the failure's own ([`Failure::command`]).
///
/// # Arguments
///
/// * `source` - What was asked for
/// * `builder` - The plugin's builder; `None` for an unknown plugin
/// * `failure` - Why the build failed
/// * `console` - Where the advice goes
///
/// # Returns
///
/// - [`Failure::NotApproved`] (`not_approved`): untrusted code
/// - [`Failure::Usage`] (`invalid_input`): an argument the build refused
///   ([`is_refused_argument`])
/// - [`Failure::Advised`]: one of these, with the advice to use a container
/// - [`Failure::command`]'s for anything else (`build_failed` when there is
///   no more precise code)
fn failed(
    source: &SourceArgs,
    builder: Option<&dyn Builder>,
    failure: BuildFailure,
    console: &mut Console<'_>,
) -> Failure {
    let error = match failure {
        BuildFailure::NotApproved(message) => return Failure::NotApproved(message),
        BuildFailure::Advised { failure, advice } => {
            return failed(source, builder, *failure, console).advised(advice);
        }
        BuildFailure::Core(error) => error,
    };
    if let Some(advice) = raise_advice(&error, &BUILD_LIMITS) {
        (console.err)(&format!("{advice}\n"));
        console.note(HINT, &advice);
    }
    if builder.is_some_and(|builder| is_refused_argument(source, builder, &error)) {
        return Failure::Usage(error.to_string());
    }
    Failure::command(error, BUILD_FAILED)
}

/// Whether `error` is the core's refusal of `--ver` or `--variants`: it has
/// no type of its own, so scripts could not tell it from a broken build.
///
/// # Arguments
///
/// * `source` - The arguments
/// * `builder` - The plugin's builder
/// * `error` - Why the build failed
fn is_refused_argument(source: &SourceArgs, builder: &dyn Builder, error: &Error) -> bool {
    let Error::Build(message) = error else {
        return false;
    };
    // An unsafe version is refused before anything that can fail so.
    let is_unsafe = |version: &String| !apvm_core::is_safe_version(version);
    if source.version.as_ref().is_some_and(is_unsafe) {
        return true;
    }
    let variants = source.variants.iter().flatten().map(String::as_str);
    let refusal = builder.validate_variants(&variants.collect::<Vec<_>>());
    matches!(refusal, Err(Error::Build(refusal)) if refusal == *message)
}

/// `path` as documents show it: always text, whatever its bytes.
fn shown(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
pub(crate) mod tests;
