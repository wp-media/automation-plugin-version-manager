//! Build command implementation.
//!
//! Handles building plugins from git references (PR, branch, tag, commit).
//! Provides visual progress via an indicatif spinner in normal mode, or
//! full output in verbose mode (`-v`/`--verbose`). Code that does not come
//! from the plugin's registry repository (a fork PR, a `--repo` clone of
//! another origin) is built only once the user approves it ([`approval`])
//! or passes `--trust-fork`. `--repo` builds from a local clone ([`local`]),
//! `--from-repo` from another GitHub repository ([`from_repo`]). `--timeout`
//! and `--step-timeout` limit how long it may take ([`BuildArgs::limits`]).
//! `--license` puts a stored license into the delivered zip; its name is
//! shown only once it is found, as an unknown one may be the key. It is looked
//! up before anything typed is used or shown, as that may be the key too.
//! Without the option, a build typed at a terminal uses the default license
//! ([`default_license`]). What is to know about building on this system, such as
//! its PHP, is worded in one place ([`advice`]).
//! `--container` and `--no-container`, or else the config file, decide whether
//! the plugin's commands run in a container ([`container`]).
//! Text and `--json` ([`json`]) share the whole run ([`BuildArgs::run`]);
//! only where it is shown ([`View`]) and what follows it differ.

pub(crate) mod advice;
pub(crate) mod approval;
pub(crate) mod container;
pub(crate) mod default_license;
pub(crate) mod from_repo;
pub(crate) mod json;
pub(crate) mod local;

use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};

use apvm_core::build::plugins::VersionRequirement;
use apvm_core::build::progress::{BuildEvent, ClosureReporter};
use apvm_core::git::GitHubRepo;
use apvm_core::projects::ProjectRegistry;
use apvm_core::{
    Advisor, Apvm, ArtifactOrigin, BuildLimits, ForkApproval, License, LocalOrigin,
    ProducedArtifact, RefSource, ResolvedRef, Result,
};
use apvm_sites::printable;

use super::container::ContainerSettings;
use super::inventory::{Console, Failure};
use super::json::Reply;
use super::license::{self, Typed};
use crate::color::{self, Color};
use crate::status;
use crate::usual_path;

pub use approval::BuildFailure;
use container::{BuildContainerArgs, Placed, Recommend};
use json::BuildNotes;

/// The longest time limit `--timeout` and `--step-timeout` take, and
/// `--build-timeout` and `--build-step-timeout` of `apvm wp install`, in
/// seconds: 24 h, as good as none.
const MAX_LIMIT_SECS: u64 = 24 * 60 * 60;

/// Kind of the warning that the delivered zip holds a license key.
const LICENSE_IN_ZIP: &str = "license_in_zip";

/// Arguments for the build command.
#[derive(Args, Debug)]
#[command(after_long_help = "\
\x1b[1;4mGit Reference Formats:\x1b[0m

  The <GIT_REF> argument accepts many formats. APVM auto-detects the type,
  or you can use an explicit prefix for disambiguation.

  \x1b[1mAutomatic detection (no prefix):\x1b[0m
    123               PR #123 (or branch if PR doesn't exist)
    develop           Branch name
    v1.0.0            Tag (if exists) or branch
    abc1234           Commit SHA (7-40 hex chars)
    5.6.8             Version → tries GitHub Release first, then tag/branch

  \x1b[1mExplicit prefixes:\x1b[0m
    pr:123            Force PR interpretation
    branch:main       Force branch interpretation
    tag:v1.0.0        Force tag interpretation
    commit:abc1234    Force commit interpretation
    release:v5.6.8    Download pre-built assets from a specific GitHub Release

  PRs (fork, closed or merged too) build from GitHub's refs/pull/<N>/head at
  the PR's head commit; a fork PR of another owner asks first (see
  --trust-fork).

\x1b[1;4mSpecial Keywords (tags):\x1b[0m

  Tags are sorted by creation date (most recent first).

  \x1b[1mStable (excludes -alpha, -beta, -rc tags):\x1b[0m
    tag:latest-stable       Latest stable tag
    tag:previous-stable     Previous stable tag

  \x1b[1mAny (includes prereleases):\x1b[0m
    tag:latest              Very latest tag (any kind)
    tag:previous-latest     Tag right before the latest

\x1b[1;4mSpecial Keywords (releases):\x1b[0m

  Releases are fetched from the GitHub Releases API.
  Drafts are always excluded.

  \x1b[1mStable (excludes prereleases):\x1b[0m
    release:latest-stable   Latest stable release (non-prerelease, non-draft)
    release:previous-stable Previous stable release

  \x1b[1mAny (includes prereleases):\x1b[0m
    release:latest          Very latest non-draft release
    release:previous-latest Previous non-draft release

\x1b[1;4mLocal repository (--repo <DIR>):\x1b[0m

  Builds <GIT_REF> from a local clone instead of GitHub; the clone is only
  read (the build runs in a temp clone). <DIR> may be any directory inside
  it (relative to the current directory): its repository's root is used
  and shown in the Reference line. Local builds are never cached.

    HEAD, branch:x, tag:x, commit:abc1234, a SHA, origin/x, HEAD~2
                      Resolved in the clone (bare name: tag, then branch,
                      then commit); pr: and release: are refused
    --uncommitted     Adds staged, unstaged and untracked (not ignored)
                      changes on top of HEAD (<GIT_REF> must be HEAD's commit)

  --uncommitted: untracked symlinks are skipped (warning), and so are
  files named *-licensed-*.zip or .apvm-licensed-*.tmp (any case), staged
  ones too: they hold a license key (a committed one is built as
  committed; warning if changed); it refuses
  symlinks that resolve outside the repository, including committed ones;
  files marked assume-unchanged/skip-worktree are built as committed
  (warning); only committed .gitattributes rules apply to line endings.

  Trust: a clone whose 'origin' is missing or is not a repository of the
  plugin's owner on github.com, or whose built commit is the tip of a
  branch tracking a PR ref or a remote that is not such a repository, asks
  first (see --trust-fork). For gh pr checkout of a fork PR, which applies
  depends on the PR: if the fork is already a remote or the PR allows edits
  by maintainers, gh tracks the fork's remote, otherwise refs/pull/N/head;
  both ask.
  Not detected: fork code fetched without tracking, merged into another
  branch, checked out detached, or an older commit of a PR branch.

  Examples:
    apvm build wp-rocket HEAD ./out --repo ~/src/wp-rocket
    apvm build backwpup HEAD --repo . --uncommitted

\x1b[1;4mOther GitHub repository (--from-repo <OWNER/REPO>):\x1b[0m

  Builds <GIT_REF> (PR, branch, tag or commit; not a release) from that
  repository; never cached. Asks first unless the plugin's owner owns it
  (see --trust-fork).
")]
pub struct BuildArgs {
    /// What to build: the plugin, the git reference, `--ver`,
    /// `--variants`, `--no-cache` (shared with `apvm wp install`)
    #[command(flatten)]
    pub source: SourceArgs,

    /// Output directory for build artifacts
    ///
    /// Ignored (with a warning) when `--warm-cache` is set: warming delivers
    /// nothing to an output directory.
    #[arg(default_value = ".")]
    pub output: PathBuf,

    /// Warm the artifact cache instead of producing output
    ///
    /// Runs the exact same pipeline as a normal build — resolve the reference,
    /// reuse whatever is already cached, and build or download only what is
    /// missing — then stores everything into the cache (when it is on and
    /// usable). The one difference is that it delivers nothing to an output
    /// directory; its purpose is to prime the cache so a later build of the
    /// same reference is an instant hit. When the cache is off, unusable or
    /// refuses the write, the run still succeeds; its summary says `Cache not
    /// warmed` or `Cache partly warmed` if files are missing from the cache.
    ///
    /// Cannot be combined with `--no-cache` (warming *is* a cache operation). An
    /// output directory is accepted but ignored (with a warning).
    // The conflicts live here, not on the shared `--repo`: `apvm wp install`
    // flattens the same arguments and has no `warm_cache` to name.
    #[arg(
        long = "warm-cache",
        conflicts_with_all = ["no_cache", "repo", "from_repo", "license"]
    )]
    pub warm_cache: bool,

    /// Stop the build when it takes longer than this in all, in seconds (at
    /// most 86400: 24 h)
    ///
    /// Counts until the artifacts are delivered (with `--warm-cache`: until
    /// they are cached), and starts anew once you approve untrusted code. Does
    /// not count: the time your answer takes, and what comes before the build
    /// starts: opening the `--repo` clone (stopped when it alone takes this
    /// long, or `--step-timeout`), and at most 10 s each for `gh` and for the
    /// lock of a cache that does not exist yet. Counts: time in which apvm is
    /// suspended (Ctrl+Z).
    ///
    /// Waiting for another build of the same artifacts counts too. It takes at
    /// most a quarter of this time, or `--step-timeout` if shorter (15 min by
    /// default); then the build runs in the time left. `--no-cache` never
    /// waits.
    // On `BuildArgs`, not on the arguments `apvm wp install` shares: it has
    // `--build-timeout` and `--build-step-timeout`, as `--timeout` means
    // something else in the `wp` commands.
    #[arg(
        long,
        value_name = "SECS",
        value_parser = limit_parser,
        default_value_t = BuildLimits::DEFAULT_BUILD.as_secs()
    )]
    pub timeout: u64,

    /// Stop the build when one of its steps takes longer than this, in seconds
    /// (at most 86400: 24 h)
    ///
    /// A step is a lookup on GitHub, opening the `--repo` clone, the clone,
    /// the checkout, each tool install or build command, or the downloads of a
    /// release; with `--container` also making its image and each copy into it
    /// or out of it. `--timeout` still ends the whole build: raise both for a step
    /// that needs longer than that.
    #[arg(
        long,
        value_name = "SECS",
        value_parser = limit_parser,
        default_value_t = BuildLimits::DEFAULT_STEP.as_secs()
    )]
    pub step_timeout: u64,

    /// Where the code may come from and whether it is trusted
    /// (`--trust-fork`, `--repo`, `--uncommitted`, `--from-repo`; shared
    /// with `apvm wp install`)
    #[command(flatten)]
    pub origin: OriginArgs,

    /// Where the build commands run (`--container`, `--no-container`)
    #[command(flatten)]
    pub container: BuildContainerArgs,
}

/// What the user set up on this machine that builds use.
#[derive(Debug, Clone, Copy)]
pub struct BuildSetup<'a> {
    /// The license file, read only for `--license` and a default license that
    /// counts.
    pub licenses: &'a Path,
    /// What the config file says about containers.
    pub containers: &'a ContainerSettings,
    /// Tells whether apvm runs in a container itself, where that default is
    /// not followed.
    pub is_inside: fn() -> bool,
    /// Makes what recommends a container for a build without one.
    pub recommend: Recommend,
}

/// Read `--timeout` or `--step-timeout` (`apvm wp install`: `--build-timeout`
/// or `--build-step-timeout`): whole seconds from 1 to [`MAX_LIMIT_SECS`].
///
/// # Arguments
///
/// * `text` - The value typed
///
/// # Errors
///
/// What it must be, for clap's message.
pub(crate) fn limit_parser(text: &str) -> std::result::Result<u64, String> {
    text.parse()
        .ok()
        .filter(|secs| (1..=MAX_LIMIT_SECS).contains(secs))
        .ok_or_else(|| {
            format!("must be a whole number of seconds from 1 to {MAX_LIMIT_SECS} (24 h)")
        })
}

/// The time limits of a build, from the options that set them.
///
/// # Arguments
///
/// * `build_secs` - For the whole build, in seconds
/// * `step_secs` - For each of its steps, in seconds
pub(crate) fn build_limits(build_secs: u64, step_secs: u64) -> BuildLimits {
    BuildLimits {
        build: Some(Duration::from_secs(build_secs)),
        step: Some(Duration::from_secs(step_secs)),
    }
}

/// Where a build's code may come from and whether it is trusted: the
/// arguments `apvm build` and `apvm wp install <PLUGIN> <GIT_REF>` share
/// besides [`SourceArgs`] (no conflict here names an argument only one of
/// them has).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginArgs {
    /// Build code that doesn't come from the registry repository (fork PRs;
    /// `--repo` clones of another origin; `--from-repo` repositories of
    /// another owner) without asking
    ///
    /// Without it, apvm shows where such code comes from and its commit, and
    /// asks `[y/N]` before anything is cloned or run (default No); a yes
    /// approves that commit only, for this run. Unless stdin and stderr are
    /// terminals (scripts, CI) nothing is asked, so the build is refused
    /// unless this flag is passed. Building runs that code's own npm/composer
    /// scripts: on the system with your permissions, only without well-known
    /// credential variables (`GITHUB_TOKEN`, `SSH_AUTH_SOCK`, …); with
    /// `--container` away from your files, keys and token, but not from your
    /// network.
    #[arg(long = "trust-fork")]
    pub trust_fork: bool,

    /// Build from this local clone instead of GitHub (never cached)
    ///
    /// <GIT_REF> is resolved in the clone (`HEAD`, a branch, a tag, a SHA,
    /// `origin/x`); the clone is only read. Any directory inside it works
    /// (relative to the current directory): the repository's root is used
    /// and shown. A clone that may not hold the registry repository's code
    /// asks first (see `--trust-fork`). Conflicts with `--warm-cache`.
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// With `--repo`: add staged, unstaged and untracked (not ignored)
    /// changes on top of HEAD
    ///
    /// <GIT_REF> must resolve to HEAD's commit. Untracked symlinks are
    /// skipped, and so are files that hold a license key by their name
    /// (`*-licensed-*.zip`, `.apvm-licensed-*.tmp`; a committed one is built
    /// as committed); symlinks that resolve outside the repository,
    /// committed ones included, refuse the build; assume-unchanged/skip-worktree
    /// files are built as committed (warning); only committed
    /// `.gitattributes` rules apply to line endings.
    #[arg(long, requires = "repo")]
    pub uncommitted: bool,

    /// Build from another GitHub repository, OWNER/REPO (never cached)
    ///
    /// <GIT_REF> (a PR, branch, tag or commit; not a release) is resolved
    /// in that repository and built at the commit it resolves to. A
    /// repository of the registry repository's owner is trusted; another
    /// owner's asks first (see `--trust-fork`). A private one needs a
    /// token that can read it. Conflicts with `--repo` and `--warm-cache`.
    #[arg(
        long,
        value_name = "OWNER/REPO",
        value_parser = GitHubRepo::parse,
        conflicts_with = "repo"
    )]
    pub from_repo: Option<GitHubRepo>,
}

impl OriginArgs {
    /// What was typed here, for [`license::stored`], which refuses a key among
    /// it.
    pub(crate) fn typed(&self) -> Vec<Typed> {
        // Every field is named, so that a new one is not forgotten.
        let Self {
            trust_fork: _,
            repo,
            uncommitted: _,
            from_repo,
        } = self;
        let repo = repo.iter().map(|it| ("--repo", it.into()));
        let from_repo = from_repo.iter().map(|it| it.full_name().into());
        repo.chain(from_repo.map(|it| ("--from-repo", it)))
            .collect()
    }
}

/// What one run of `apvm build` builds, fixed before the first attempt and
/// shared by its retry ([`BuildArgs::attempt`]).
struct Job {
    /// The explicit `--ver`, if any (core applies the builder's default).
    version: Option<String>,
    /// The variants to build.
    variants: Vec<String>,
    /// The normalized git reference.
    git_ref: String,
    /// The absolute output directory (empty when warming).
    output_dir: PathBuf,
    /// `--repo`: the local repository (its root), else `None`.
    local: Option<LocalOrigin>,
    /// `--from-repo`: the other GitHub repository, as typed, else `None`.
    from_repo: Option<GitHubRepo>,
    /// How long each attempt may take.
    limits: BuildLimits,
    /// The stored license for the zip: `--license`'s, or the default one when
    /// it counts. Looked up once, so an approved retry uses the same one.
    license: Option<License>,
    /// Where it runs: the same for an approved retry, as the question was about
    /// exactly that.
    placed: Placed,
    /// Tells about a build on this system. One for all attempts, so an engine
    /// is looked for once.
    advisor: Advisor,
}

/// How a run of `apvm build` is shown.
#[derive(Clone)]
struct View {
    /// `--verbose`: every event on stderr instead of a spinner.
    verbose: bool,
    /// With `--json`, keeps what the document's notices will hold; `None`
    /// for text.
    notes: Option<BuildNotes>,
    /// Whether stdin, stdout and stderr are all terminals
    /// ([`default_license::all_terminals`]).
    all_terminals: bool,
}

impl View {
    /// Whether the run answers with a document (`--json`).
    fn is_json(&self) -> bool {
        self.notes.is_some()
    }

    /// Print a line of the run's text: on stdout, or on stderr with `--json`
    /// (stdout holds only the document).
    ///
    /// # Arguments
    ///
    /// * `line` - The line, without its end (empty for a blank line)
    ///
    /// # Panics
    ///
    /// When stdout is closed, as `println!` does ([`crate::broken_pipe::run`]
    /// ends the command then); with `--json`, as [`status::print_line`].
    fn say(&self, line: &str) {
        if self.is_json() {
            status::print_line(line);
        } else {
            println!("{line}");
        }
    }

    /// Tell something on stderr, and keep it for the document.
    ///
    /// # Arguments
    ///
    /// * `label` - What the line starts with (`Warning`)
    /// * `kind` - The notice's stable kind (`variants_ignored`)
    /// * `message` - What to tell
    fn tell(&self, label: &str, kind: &'static str, message: &str) {
        status::print_line(&format!("{label}: {message}"));
        self.note(kind, message);
    }

    /// [`Self::tell`], but a stderr that can't be written stops nothing: for
    /// what must not change how the build ends.
    ///
    /// # Arguments
    ///
    /// * `label`, `kind`, `message` - As there
    fn try_tell(&self, label: &str, kind: &'static str, message: &str) {
        status::try_print_line(&format!("{label}: {message}"));
        self.note(kind, message);
    }

    /// Keep a notice for the document, if there is one.
    ///
    /// # Arguments
    ///
    /// * `kind`, `message` - As for [`Self::tell`]
    fn note(&self, kind: &'static str, message: &str) {
        if let Some(notes) = &self.notes {
            notes.add(kind, message);
        }
    }

    /// Warn that the delivered zip holds a license key, if it does.
    ///
    /// # Arguments
    ///
    /// * `output` - What the build delivered
    fn warn_of_key(&self, output: &apvm_core::BuildOutput) {
        if let Some(name) = &output.license {
            let message = format!("The zip holds the key of license '{name}': do not share it.");
            self.tell("Warning", LICENSE_IN_ZIP, &message);
        }
    }

    /// Keep what the document needs of a build event that is shown.
    ///
    /// # Arguments
    ///
    /// * `event` - The build's event
    /// * `suffix` - What follows the resolved reference ([`reference_suffix`])
    fn keep(&self, event: &BuildEvent, suffix: &str) {
        if let Some(notes) = &self.notes {
            notes.keep(event, suffix);
        }
    }
}

/// What to build: the source arguments `apvm build` and `apvm wp install
/// <PLUGIN> <GIT_REF>` share (plan §5.4).
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct SourceArgs {
    /// Plugin name (e.g., "backwpup")
    pub plugin: String,

    /// Git reference: PR number, branch, tag, commit, or release
    #[arg(long_help = "Git reference to build from.\n\n\
            Supports automatic detection or explicit prefixes:\n\
            \x20 123, #123             → Build from PR #123\n\
            \x20 develop               → Build from branch\n\
            \x20 tag:v5.0.0            → Build from specific tag\n\
            \x20 tag:latest-stable     → Latest stable tag (no alpha/beta/rc)\n\
            \x20 tag:previous-stable   → Previous stable tag\n\
            \x20 tag:latest            → Very latest tag (including prereleases)\n\
            \x20 tag:previous-latest   → Tag before the very latest\n\
            \x20 abc1234               → Build from commit SHA\n\
            \x20 release:5.6.8         → Download pre-built GitHub Release\n\
            \x20 release:latest-stable → Latest stable release\n\
            \x20 release:latest        → Very latest non-draft release\n\n\
            Run 'apvm build --help' for the full reference guide.")]
    pub git_ref: String,

    /// Package version (default: plugin-specific, e.g., 9.99.99 for BackWPup)
    ///
    /// Letters, digits, '.', '_', '+' or '-', at most 64. One with '+apvm-' in
    /// it is refused: that marks what apvm itself keeps in its cache.
    #[arg(id = "pkg_version", short = 'v', long = "ver")]
    pub version: Option<String>,

    /// Comma-separated variants to build (default: plugin-specific)
    ///
    /// Example: --variants free,pro-en
    #[arg(long, value_delimiter = ',')]
    pub variants: Option<Vec<String>>,

    /// Bypass the artifact cache for this build (still builds and warms the
    /// cache unless caching is disabled in config; no effect with `--repo`
    /// or `--from-repo`, never cached)
    #[arg(long)]
    pub no_cache: bool,

    /// Put this stored WP Rocket license into the delivered zip (see `apvm
    /// license`)
    ///
    /// Only for wp-rocket. The zip is named `…-licensed-<NAME>.zip` and holds
    /// your key: do not share it. The build is cached without the license.
    /// Without it, a default license (see `apvm license default`) is used when
    /// stdin, stdout and stderr are all terminals, and never with --json.
    // No value parser: clap would quote a refused value, which may be the key.
    #[arg(long, value_name = "NAME")]
    pub license: Option<String>,

    /// Leave the default license out of the zip (see `apvm license default`)
    #[arg(long, conflicts_with = "license")]
    pub no_license: bool,
}

impl std::ops::Deref for BuildArgs {
    type Target = SourceArgs;

    /// `apvm build`'s arguments extend [`SourceArgs`]: its fields and
    /// methods read through (`args.plugin`, `args.normalize_ref()`).
    fn deref(&self) -> &SourceArgs {
        &self.source
    }
}

impl std::ops::DerefMut for BuildArgs {
    /// See the [`Deref`](std::ops::Deref) impl.
    fn deref_mut(&mut self) -> &mut SourceArgs {
        &mut self.source
    }
}

impl SourceArgs {
    /// Normalize git ref input.
    ///
    /// Strips `#` prefix from PR numbers (e.g., `#123` → `123`).
    /// Everything else passes through unchanged — the library handles
    /// automatic detection of PRs, branches, tags, and commits.
    pub fn normalize_ref(&self) -> String {
        let trimmed = self.git_ref.trim();

        // Strip #123 → 123 (library auto-detects bare digits as PR)
        if let Some(num) = trimmed.strip_prefix('#')
            && !num.is_empty()
            && num.chars().all(|c| c.is_ascii_digit())
        {
            return num.to_string();
        }

        trimmed.to_string()
    }

    /// What was typed here, for [`license::stored`], which refuses a key among
    /// it. A plugin that apvm knows is left out: it is no key, and is shown in
    /// any case.
    ///
    /// # Arguments
    ///
    /// * `registry` - The plugins apvm knows
    pub(crate) fn typed(&self, registry: &ProjectRegistry) -> Vec<Typed> {
        // Every field is named, so that a new one is not forgotten.
        let Self {
            plugin,
            git_ref,
            version,
            variants,
            no_cache: _,
            // Not repeated unless it is a stored license's name.
            license: _,
            no_license: _,
        } = self;
        let unknown_plugin = Some(plugin).filter(|plugin| registry.get(plugin).is_err());
        let plugin = unknown_plugin.map(|it| ("<PLUGIN>", it.into()));
        let version = version.iter().map(|it| ("--ver", it.into()));
        let variants = variants.iter().flatten();
        plugin
            .into_iter()
            .chain([("<GIT_REF>", git_ref.into())])
            .chain(version)
            .chain(variants.map(|it| ("--variants", it.into())))
            .collect()
    }

    /// The license `--license` names, once it is known that nothing else typed
    /// holds a stored key. Whether the plugin takes a license is the caller's
    /// to check.
    ///
    /// # Arguments
    ///
    /// * `licenses` - The license file
    /// * `typed` - All that was typed to the command, [`Self::typed`]'s included
    ///
    /// # Returns
    ///
    /// `None` without `--license`: the file is not read then.
    ///
    /// # Errors
    ///
    /// Those of [`license::stored`], which repeat nothing typed.
    pub(crate) fn stored_license(
        &self,
        licenses: &Path,
        typed: &[Typed],
    ) -> Result<Option<License>> {
        let Some(name) = &self.license else {
            return Ok(None);
        };
        license::stored(name, typed, licenses).map(Some)
    }

    /// Whether `--ver` is structurally ignored by `builder` — its version
    /// comes only from source, never from a build parameter. Known before any
    /// network or build work, unlike a release/cache version mismatch (which
    /// depends on ref resolution and is reported later instead).
    pub fn version_ignored(&self, builder: &dyn apvm_core::build::plugins::Builder) -> bool {
        self.version.is_some() && builder.version_requirement() == VersionRequirement::Embedded
    }

    /// Whether `--variants` is structurally ignored by `builder` — a
    /// single-variant plugin has nothing to select between.
    fn variants_ignored(&self, builder: &dyn apvm_core::build::plugins::Builder) -> bool {
        self.variants.is_some() && !builder.has_variants()
    }
}

impl BuildArgs {
    /// Whether `--output`/`[OUTPUT]` was passed explicitly rather than left at
    /// its default (`.`).
    ///
    /// Used to decide whether to warn that `--warm-cache` ignores it. This is a
    /// textual comparison against the default value — a user who explicitly types `.`
    /// is (harmlessly) treated the same as one who passed nothing, since the
    /// resulting behavior is identical either way.
    fn output_was_explicit(&self) -> bool {
        self.output != std::path::Path::new(".")
    }

    /// The command's `--json` answer ([`json::reply`]).
    ///
    /// # Arguments
    ///
    /// * `apvm` - The apvm instance
    /// * `setup` - The license file and the container settings
    /// * `verbose` - `--verbose`: the build's commands and output on stderr
    /// * `console` - The run's console (`main`'s): notices for the document
    ///
    /// # Errors
    ///
    /// Those of [`json::reply`].
    pub async fn reply(
        &self,
        apvm: &Apvm,
        setup: BuildSetup<'_>,
        verbose: bool,
        console: &mut Console<'_>,
    ) -> std::result::Result<Reply, Failure> {
        let ask = &mut approval::ask_on_terminal;
        let terminals = default_license::all_terminals();
        json::reply(self, apvm, setup, verbose, terminals, ask, console).await
    }

    /// Execute the build command, for text output: [`run`](Self::run), then
    /// the results summary, which differs for a build and a cache warm, and
    /// the warning about a zip with a license.
    ///
    /// # Arguments
    ///
    /// * `apvm` - The apvm instance
    /// * `setup` - The license file and the container settings
    /// * `verbose` - `--verbose`: the build's commands and output on stderr
    ///
    /// # Errors
    ///
    /// Those of [`run`](Self::run).
    pub async fn execute(
        &self,
        apvm: &Apvm,
        setup: BuildSetup<'_>,
        verbose: bool,
    ) -> std::result::Result<(), BuildFailure> {
        let view = View {
            verbose,
            notes: None,
            all_terminals: default_license::all_terminals(),
        };
        let (_, result) = self
            .run(apvm, setup, &view, &mut approval::ask_on_terminal)
            .await?;
        if self.warm_cache {
            print!("{}", warm_report(&result, &apvm.config.cache_dir));
        } else {
            Self::print_build_summary(&result);
        }
        view.warn_of_key(&result);
        Ok(())
    }

    /// Build, or warm the cache, with everything shown before the results:
    /// ignored arguments, the header, the progress and the resolved
    /// reference ([`attempt`](Self::attempt)), then a blank line.
    ///
    /// A fork PR or an untrusted `--repo` clone is asked about first
    /// ([`approval::run_approved`]).
    ///
    /// # Arguments
    ///
    /// * `apvm` - The apvm instance
    /// * `setup` - The license file and the container settings
    /// * `view` - How it is shown
    /// * `ask` - Asks whether untrusted code may be built
    ///
    /// # Returns
    ///
    /// What was asked for, and what the build delivered.
    ///
    /// # Errors
    ///
    /// [`BuildFailure::NotApproved`] when untrusted code was not approved;
    /// [`BuildFailure::Core`] for any core error (an unusable license, a
    /// value that holds a stored key beside it, an unknown plugin and an
    /// unusable `--repo` before anything but a line about the default license
    /// is printed; what the config file calls an engine and is none).
    async fn run(
        &self,
        apvm: &Apvm,
        setup: BuildSetup<'_>,
        view: &View,
        ask: approval::Ask<'_>,
    ) -> std::result::Result<(Job, apvm_core::BuildOutput), BuildFailure> {
        // First: the errors of all that follows may repeat what was typed.
        let license = self.license(&apvm.registry, setup.licenses, view)?;
        let project = apvm.registry.get(&self.plugin)?;
        let builder = project.builder.as_ref();
        let placed = self.container.place(setup.containers, setup.is_inside);
        let advisor = self.container.advisor(
            &placed,
            project,
            setup.containers,
            setup.is_inside,
            setup.recommend,
        );
        // `--repo`: its work-tree root, shown in the Reference line and
        // built as is (a parent repository found from a subdirectory is
        // therefore visible).
        let local = local::open_origin(&self.origin, self.limits()).await?;
        let job = Job {
            license,
            placed,
            advisor,
            ..self.job(builder, local)
        };
        self.announce(builder, &job, view);

        let registry = approval::registry_name(project);
        let terms = approval::Terms {
            trust: self.origin.trust_fork,
            registry: &registry,
            advisor: &job.advisor,
            told: view.notes.as_ref(),
        };
        let result = approval::run_approved(terms, ask, |approval, show_reference| {
            self.attempt(apvm, &job, approval, view, show_reference)
        })
        .await?;
        // Separates the live/header area from what follows.
        view.say("");
        Ok((job, result))
    }

    /// All that was typed and is shown or repeated in an error, but for what
    /// [`SourceArgs::typed`] leaves out.
    ///
    /// # Arguments
    ///
    /// * `registry` - The plugins apvm knows
    pub fn typed(&self, registry: &ProjectRegistry) -> Vec<Typed> {
        // Every field is named, so that a new one is not forgotten.
        let Self {
            source,
            output,
            warm_cache: _,
            timeout: _,
            step_timeout: _,
            origin,
            container: _,
        } = self;
        let output = vec![("[OUTPUT]", output.into())];
        [source.typed(registry), origin.typed(), output].concat()
    }

    /// The license for the zip: the one `--license` names, else the default
    /// one when it counts ([`default_license::name`]).
    ///
    /// # Arguments
    ///
    /// * `registry` - The plugins apvm knows
    /// * `licenses` - The license file
    /// * `view` - Where the use of the default is told
    ///
    /// # Returns
    ///
    /// `None` without either: the license file is not read then.
    ///
    /// # Errors
    ///
    /// Those of [`Self::license_called`] and [`default_license::name`].
    fn license(
        &self,
        registry: &ProjectRegistry,
        licenses: &Path,
        view: &View,
    ) -> Result<Option<License>> {
        if self.license.is_some() {
            return self.stored_license(registry, licenses);
        }
        default_license::name(self, registry, licenses, view)?
            .map(|name| self.license_called(&name, registry, licenses))
            .transpose()
    }

    /// The license `--license` names ([`Self::license_called`]).
    ///
    /// # Arguments
    ///
    /// * `registry` - The plugins apvm knows
    /// * `licenses` - The license file
    ///
    /// # Returns
    ///
    /// `None` without `--license`: the file is not read then.
    ///
    /// # Errors
    ///
    /// Those of [`Self::license_called`].
    fn stored_license(
        &self,
        registry: &ProjectRegistry,
        licenses: &Path,
    ) -> Result<Option<License>> {
        let name = self.license.as_deref();
        name.map(|name| self.license_called(name, registry, licenses))
            .transpose()
    }

    /// The stored license called `name`, once it is known that nothing typed
    /// holds a stored key and that the plugin takes a license.
    ///
    /// # Arguments
    ///
    /// * `name` - `--license`'s value, or the default license's name
    /// * `registry` - The plugins apvm knows
    /// * `licenses` - The license file
    ///
    /// # Errors
    ///
    /// Those of [`license::stored`], which repeat nothing typed, then those of
    /// [`ProjectRegistry::license_file`]: an unknown plugin, or one that takes
    /// no license.
    fn license_called(
        &self,
        name: &str,
        registry: &ProjectRegistry,
        licenses: &Path,
    ) -> Result<License> {
        let license = license::stored(name, &self.typed(registry), licenses)?;
        registry.license_file(&self.plugin, &license)?;
        Ok(license)
    }

    /// Show what is about to be done: first the arguments the plugin or
    /// `--warm-cache` ignores, then the header, without them.
    ///
    /// The resolved reference (branch/tag/commit/PR/release) is not known
    /// yet: the build prints it once it is, below this header and above the
    /// spinner ([`BuildEvent::ReferenceResolved`]).
    ///
    /// # Arguments
    ///
    /// * `builder` - The plugin's builder
    /// * `job` - What is built
    /// * `view` - Where it is shown
    fn announce(&self, builder: &dyn apvm_core::build::plugins::Builder, job: &Job, view: &View) {
        // Captured as bools (not just warnings) so the header can skip
        // echoing a value that will not be honored.
        let version_ignored = self.version_ignored(builder);
        if version_ignored {
            view.tell(
                "Warning",
                "version_ignored",
                &format!(
                    "--ver ignored for '{}' (version is embedded in source)",
                    self.plugin
                ),
            );
        }
        let variants_ignored = self.variants_ignored(builder);
        if variants_ignored {
            view.tell(
                "Warning",
                "variants_ignored",
                &format!(
                    "--variants ignored for '{}' (single-variant plugin)",
                    self.plugin
                ),
            );
        }
        // Warming delivers nothing, so an explicitly passed output directory
        // is accepted but ignored — flagged with a warning rather than
        // rejected outright.
        if self.warm_cache && self.output_was_explicit() {
            view.tell(
                "Note",
                "output_ignored",
                &format!(
                    "output directory '{}' is ignored with --warm-cache (nothing is delivered)",
                    printable(&self.output.to_string_lossy())
                ),
            );
        }

        // Typed values are shown cut and escaped (the reference is not
        // resolved yet, the variants not checked).
        let shown_ref = apvm_core::git::shown_ref(&job.git_ref);
        if self.warm_cache {
            view.say(&format!(
                "Warming cache for {} from {shown_ref}",
                self.plugin
            ));
        } else {
            view.say(&format!("Building {} from {shown_ref}", self.plugin));
        }
        if let Some(ref v) = job.version
            && !version_ignored
        {
            // Echoed before the core validates it, so cut and escape: a newline
            // or terminal escape in `--ver` must not forge output lines or drive
            // the TTY, nor a huge value flood it. Identity for every accepted
            // version (at most 64 safe characters).
            view.say(&format!("  Version: {}", apvm_sites::printable_clipped(v)));
        }
        if !job.variants.is_empty() && !variants_ignored {
            let shown: Vec<String> = job
                .variants
                .iter()
                .map(|variant| apvm_sites::printable_clipped(variant))
                .collect();
            view.say(&format!("  Variants: {}", shown.join(", ")));
        }
        if let Some(license) = &job.license {
            view.say(&format!("  License: {}", license.name()));
        }
        // Warming has no output directory to report.
        if !self.warm_cache {
            view.say(&format!(
                "  Output: {}",
                printable(&job.output_dir.to_string_lossy())
            ));
        }
    }

    /// What this run builds, the same way for registry, `--repo` and
    /// `--from-repo` builds: only the explicit `--ver` (core applies the
    /// builder's default, so a release download can tell "user provided"
    /// from "none"), the variants
    /// ([`resolve_variants`](Self::resolve_variants)), the normalized ref,
    /// the absolute output directory (empty when warming), where the code
    /// comes from and the time limits. No license, on this system, and
    /// nothing to recommend: [`run`](Self::run) adds these.
    ///
    /// # Arguments
    ///
    /// * `builder` - The plugin's builder (its default variants)
    /// * `local` - The `--repo` repository, if any
    fn job(
        &self,
        builder: &dyn apvm_core::build::plugins::Builder,
        local: Option<LocalOrigin>,
    ) -> Job {
        Job {
            version: self.version.clone(),
            variants: self.resolve_variants(builder),
            git_ref: self.normalize_ref(),
            output_dir: self.absolute_output(),
            local,
            from_repo: self.origin.from_repo.clone(),
            limits: self.limits(),
            license: None,
            placed: Placed::default(),
            advisor: Advisor::warn_only(),
        }
    }

    /// How long the build may take: `--timeout` in all, `--step-timeout` for
    /// each step.
    fn limits(&self) -> BuildLimits {
        build_limits(self.timeout, self.step_timeout)
    }

    /// The output directory as an absolute path (symlinks resolved when it
    /// exists, else joined to the current directory); empty when warming.
    fn absolute_output(&self) -> PathBuf {
        if self.warm_cache {
            return PathBuf::new();
        }
        usual_path::canonicalize(&self.output).unwrap_or_else(|_| {
            std::env::current_dir()
                .map(|cwd| cwd.join(&self.output))
                .unwrap_or_else(|_| self.output.clone())
        })
    }

    /// One attempt at the build under `approval`, with its progress display:
    /// every event on stderr in verbose mode, else a spinner, cleared when
    /// the attempt ends (so a question asked after it starts on a clean
    /// line).
    ///
    /// # Arguments
    ///
    /// * `apvm` - The APVM instance
    /// * `job` - What to build
    /// * `approval` - The approval of untrusted code
    /// * `view` - How it is shown
    /// * `show_reference` - Whether to print the resolved reference (`false`
    ///   on a retry: the first attempt already printed it)
    ///
    /// # Errors
    ///
    /// Those of [`dispatch`](Self::dispatch).
    async fn attempt(
        &self,
        apvm: &Apvm,
        job: &Job,
        approval: ForkApproval,
        view: &View,
        show_reference: bool,
    ) -> Result<apvm_core::BuildOutput> {
        let shown = move |event: &BuildEvent| shows_event(show_reference, event);
        let suffix = reference_suffix(job.local.as_ref(), job.from_repo.as_ref());
        let view = view.clone();
        let plugin = self.plugin.clone();
        let is_nested = job.placed.is_nested;
        // Only after a question, which had the advice
        let is_retry = !show_reference;
        if view.verbose {
            // Verbose mode: print everything, no spinner
            let reporter = ClosureReporter::new(move |event: &BuildEvent| {
                if shown(event) {
                    view.keep(event, &suffix);
                    verbose_event(event, &suffix);
                    advice::tell(
                        &plugin,
                        event,
                        is_retry,
                        view.notes.as_ref(),
                        &verbose_advice,
                    );
                    let show = |line: &str| status::print_line(line);
                    container::tell(event, is_nested, view.notes.as_ref(), &show);
                }
            });
            return self.dispatch(apvm, job, approval, &reporter).await;
        }
        // Normal mode: spinner with step descriptions. With `RUST_LOG` set
        // the log lines are the progress display: a drawn spinner would
        // share their stderr lines and garble both.
        let spinner = build_spinner();
        let reporter = ClosureReporter::new({
            let sp = spinner.clone();
            move |event: &BuildEvent| {
                if shown(event) {
                    view.keep(event, &suffix);
                    spinner_event(&sp, event, &|line| {
                        view.say(&spinner_reference(line, &suffix))
                    });
                    let show = |warning: &BuildEvent| spinner_advice(&sp, warning);
                    advice::tell(&plugin, event, is_retry, view.notes.as_ref(), &show);
                    let show = |line: &str| sp.suspend(|| status::print_line(line));
                    container::tell(event, is_nested, view.notes.as_ref(), &show);
                }
            }
        });
        let result = self.dispatch(apvm, job, approval, &reporter).await;
        spinner.finish_and_clear();
        result
    }

    /// Run the requested operation — a normal build, or a cache warm when
    /// `--warm-cache` was passed — sharing the caller's progress reporter.
    ///
    /// Warming makes a [`warm_request`](Self::warm_request) and delivers
    /// nothing to `output_dir`; a build makes a
    /// [`build_request`](Self::build_request). Both return a
    /// [`apvm_core::BuildOutput`]. The request is made anew for each attempt,
    /// so each has the full time limits.
    async fn dispatch(
        &self,
        apvm: &Apvm,
        job: &Job,
        approval: ForkApproval,
        reporter: &dyn apvm_core::build::progress::ProgressReporter,
    ) -> Result<apvm_core::BuildOutput> {
        if self.warm_cache {
            apvm.warm_cache(self.warm_request(job, approval), reporter)
                .await
        } else {
            apvm.build(self.build_request(job, approval), reporter)
                .await
        }
    }

    /// The core request of a cache warm: the job's version, variants, time
    /// limits, place and advisor, and `approval`. It has no output directory and
    /// no `--no-cache`.
    ///
    /// # Arguments
    ///
    /// * `job` - What to warm
    /// * `approval` - The approval of untrusted code
    fn warm_request(&self, job: &Job, approval: ForkApproval) -> apvm_core::WarmRequest {
        apvm_core::WarmRequest::new(self.plugin.clone(), job.git_ref.clone())
            .version(job.version.clone())
            .variants(job.variants.clone())
            .fork_approval(approval)
            .limits(job.limits)
            .container(job.placed.request.clone())
            .advise(Some(job.advisor.clone()))
    }

    /// The core request of a build: the job's version, variants (the same
    /// resolved set for registry and `--repo` builds), output and time limits, the
    /// per-invocation cache override, `approval`, the local repository for
    /// `--repo`, the other repository for `--from-repo`, the license, the place
    /// and the advisor.
    ///
    /// # Arguments
    ///
    /// * `job` - What to build
    /// * `approval` - The approval of untrusted code
    fn build_request(&self, job: &Job, approval: ForkApproval) -> apvm_core::BuildRequest {
        apvm_core::BuildRequest::new(
            self.plugin.clone(),
            job.git_ref.clone(),
            job.output_dir.clone(),
        )
        .version(job.version.clone())
        .variants(job.variants.clone())
        .no_cache(self.no_cache)
        .fork_approval(approval)
        .local(job.local.as_ref().map(local::source))
        .from_repo(job.from_repo.clone())
        .limits(job.limits)
        .license(job.license.clone())
        .container(job.placed.request.clone())
        .advise(Some(job.advisor.clone()))
    }

    /// Print the results summary for a normal build ([`build_summary`]).
    fn print_build_summary(result: &apvm_core::BuildOutput) {
        print!("{}", build_summary(result));
    }

    /// Resolve variants to use.
    ///
    /// Priority: CLI argument > builder default > empty (all)
    fn resolve_variants(&self, builder: &dyn apvm_core::build::plugins::Builder) -> Vec<String> {
        self.variants.clone().unwrap_or_else(|| {
            builder
                .default_variants()
                .iter()
                .map(|s| s.to_string())
                .collect()
        })
    }
}

/// What follows the resolved reference in the `Reference:` line: a
/// `--repo` build's ` (local: …)` ([`local::suffix`]), a `--from-repo`
/// build's ` (repo: <owner/repo>)` as typed ([`from_repo::suffix`]), else
/// nothing (the two are exclusive; `local` wins if both were given).
///
/// # Arguments
///
/// * `local` - The `--repo` repository, if any
/// * `from_repo` - The `--from-repo` repository, if any
pub(crate) fn reference_suffix(
    local: Option<&LocalOrigin>,
    from_repo: Option<&GitHubRepo>,
) -> String {
    match (local, from_repo) {
        (Some(origin), _) => local::suffix(origin),
        (None, Some(repo)) => from_repo::suffix(&repo.full_name()),
        (None, None) => String::new(),
    }
}

/// Whether an attempt at a build shows `event`: all of them, but the
/// resolved reference only when `show_reference` (the first attempt), so a
/// retry after the approval does not print `Reference:` twice.
///
/// # Arguments
///
/// * `show_reference` - Whether this attempt prints the reference
/// * `event` - The build's event
pub(crate) fn shows_event(show_reference: bool, event: &BuildEvent) -> bool {
    show_reference || !matches!(event, BuildEvent::ReferenceResolved { .. })
}

/// Print a build event in verbose mode (`--verbose`) on stderr
/// ([`verbose_line`]).
///
/// # Arguments
///
/// * `event` - The build's event
/// * `suffix` - What follows the resolved reference (a `--repo` build's
///   ` (local: …)`, else empty)
pub(crate) fn verbose_event(event: &BuildEvent, suffix: &str) {
    if let Some(line) = verbose_line(event, suffix) {
        status::print_line(&line);
    }
}

/// Print a warning of [`advice::tell`] as [`verbose_event`] does any other, but
/// best effort: advice never stops a build, whatever became of stderr.
///
/// # Arguments
///
/// * `warning` - The [`BuildEvent::Warning`]
pub(crate) fn verbose_advice(warning: &BuildEvent) {
    if let Some(line) = verbose_line(warning, "") {
        status::try_print_line(&line);
    }
}

/// A build event's line in verbose mode: the resolved reference
/// (`Reference: <reference><suffix>`), every phase, step, command output
/// line and warning; `None` for the events it doesn't show.
///
/// # Arguments
///
/// * `event` - The build's event
/// * `suffix` - What follows the resolved reference
fn verbose_line(event: &BuildEvent, suffix: &str) -> Option<String> {
    let line = match event {
        BuildEvent::ReferenceResolved { resolved } => {
            format!("Reference: {}{suffix}", reference_line(resolved))
        }
        BuildEvent::PhaseStarted { phase, message } => format!("[{}] {}", phase, message),
        BuildEvent::StepStarted { step } => format!("  > {} ({})", step.label, step.command),
        BuildEvent::StepCompleted { step } => format!("  ✓ {}", step.label),
        BuildEvent::CommandOutput { stream, line } => format!("  [{}] {}", stream, line),
        BuildEvent::Warning(msg) => format!("  ⚠ {}", msg),
        BuildEvent::BuildSucceeded { .. } => "[Done] Build succeeded".to_string(),
        BuildEvent::BuildFailed { reason } => format!("[FAIL] {}", reason),
        _ => return None,
    };
    Some(line)
}

/// The spinner mode's reference line: `  Reference: <line><suffix>`
/// (`line` from [`spinner_event`]).
///
/// # Arguments
///
/// * `line` - The reference ([`reference_line`])
/// * `suffix` - What follows it (a `--repo` build's ` (local: …)`, else
///   empty)
pub(crate) fn spinner_reference(line: &str, suffix: &str) -> String {
    format!("  Reference: {line}{suffix}")
}

/// The build spinner (stderr), ticking, at `Starting build...`. With
/// `RUST_LOG` set the log lines are the progress display: a drawn spinner
/// would share their stderr lines and garble both, so it stays hidden.
pub(crate) fn build_spinner() -> ProgressBar {
    let spinner = ProgressBar::new_spinner();
    if crate::tracing_requested() {
        spinner.set_draw_target(ProgressDrawTarget::hidden());
    }
    // The template is a constant known to parse; fall back to the default
    // style rather than panic if it ever did not.
    let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
        .unwrap_or_else(|_| ProgressStyle::default_spinner())
        .tick_chars("⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ");
    spinner.set_style(style);
    spinner.enable_steady_tick(Duration::from_millis(80));
    spinner.set_message("Starting build...");
    spinner
}

/// Show a build event on the spinner `sp`: phases and steps as its
/// message; the resolved reference handed to `reference` (printed above
/// the spinner, so it persists); warnings above it on stderr; a failure
/// clears it and is printed on stderr.
///
/// # Arguments
///
/// * `sp` - The spinner ([`build_spinner`])
/// * `event` - The build's event
/// * `reference` - Prints the reference line ([`reference_line`])
pub(crate) fn spinner_event(sp: &ProgressBar, event: &BuildEvent, reference: &dyn Fn(&str)) {
    match event {
        BuildEvent::ReferenceResolved { resolved } => {
            // Print above the spinner (suspend hides the bar, prints, then
            // redraws) so the line persists in the header block.
            let line = reference_line(resolved);
            sp.suspend(|| reference(&line));
        }
        BuildEvent::PhaseStarted { message, .. } => {
            sp.set_message(message.clone());
        }
        BuildEvent::StepStarted { step } => {
            sp.set_message(step.label.clone());
        }
        BuildEvent::Warning(msg) => {
            sp.suspend(|| status::print_line(&spinner_warning(msg)));
        }
        BuildEvent::BuildFailed { reason } => {
            sp.finish_and_clear();
            status::print_line(&format!("Build failed: {}", reason));
        }
        _ => {}
    }
}

/// A warning's line above the spinner.
///
/// # Arguments
///
/// * `message` - The warning
fn spinner_warning(message: &str) -> String {
    format!("⚠ {message}")
}

/// Print a warning of [`advice::tell`] as [`spinner_event`] does any other, but
/// best effort: advice never stops a build, whatever became of stderr.
///
/// # Arguments
///
/// * `sp` - The spinner ([`build_spinner`])
/// * `warning` - The [`BuildEvent::Warning`]
pub(crate) fn spinner_advice(sp: &ProgressBar, warning: &BuildEvent) {
    if let BuildEvent::Warning(message) = warning {
        sp.suspend(|| status::try_print_line(&spinner_warning(message)));
    }
}

/// The results summary of a normal build: `Build complete: <reference>`
/// (with ` (local: …)` for a `--repo` build, ` (repo: <owner/repo>)`,
/// GitHub's canonical name, for `--from-repo`), commit, version, the container
/// if it ran in one, a version override, the license if there is one, each
/// artifact with its origin, then `Source: <provenance>`
/// ([`source_summary`]; `not cached (local build)` for `--repo`, `not
/// cached (other repository)` for `--from-repo`); one line each.
///
/// # Arguments
///
/// * `result` - The build's output
pub(crate) fn build_summary(result: &apvm_core::BuildOutput) -> String {
    let suffix = result.local.as_ref().map(local::suffix).unwrap_or_default();
    let mut text = format!("Build complete: {}{suffix}\n", summary_description(result));
    text.push_str(&format!("  Commit:  {}\n", result.commit_short));
    text.push_str(&format!("  Version: {}\n", result.result.version));
    text.push_str(&container::summary_line(result.container.as_ref()));
    if let Some(line) = version_override_line(result) {
        text.push_str(&format!("{line}\n"));
    }
    if let Some(name) = &result.license {
        text.push_str(&format!("  License: {name}\n"));
    }
    text.push_str("  Artifacts:\n");
    for artifact in &result.result.artifacts {
        // Pad the plain label first so ANSI codes never affect alignment.
        let label = format!("{:<10}", artifact.origin.to_string());
        text.push_str(&format!(
            "    {} {}\n",
            color::paint(&label, origin_color(artifact.origin)),
            artifact.filename
        ));
    }
    let source = match (&result.local, &result.from_repo) {
        (Some(_), _) => local::SOURCE_SUMMARY.to_string(),
        (None, Some(_)) => from_repo::SOURCE_SUMMARY.to_string(),
        (None, None) => source_summary(&result.result.artifacts),
    };
    text.push_str(&format!("  Source: {source}\n"));
    text
}

/// The results summary of a cache warm: nothing was delivered, so it lists
/// what the cache now has. The label of an artifact is how it was obtained
/// ([`warm_origin_label`]). A warm succeeds even when it stores nothing (the
/// cache is off, damaged or not writable): what is not in the cache is then
/// told apart, and never called cached.
///
/// # Arguments
///
/// * `result` - The warm's output
/// * `cache_dir` - The cache's directory
fn warm_report(result: &apvm_core::BuildOutput, cache_dir: &Path) -> String {
    let artifacts = &result.result.artifacts;
    let is_missing = |artifact: &ProducedArtifact| !is_cached(&artifact.path, cache_dir);
    let missing = artifacts.iter().filter(|it| is_missing(it)).count();
    let outcome = WarmOutcome::of(artifacts.len(), missing);

    let mut text = format!("{}: {}\n", outcome.title(), summary_description(result));
    text.push_str(&format!("  Commit:  {}\n", result.commit_short));
    text.push_str(&format!("  Version: {}\n", result.result.version));
    text.push_str(&container::summary_line(result.container.as_ref()));
    if let Some(line) = version_override_line(result) {
        text.push_str(&format!("{line}\n"));
    }
    text.push_str(&format!("  Artifacts ({}):\n", outcome.state()));
    for artifact in artifacts {
        // Pad the plain label first so ANSI codes never affect alignment.
        let label = format!("{:<10}", warm_origin_label(artifact.origin));
        let is_exception = matches!(outcome, WarmOutcome::Partly { .. }) && is_missing(artifact);
        text.push_str(&format!(
            "    {} {}{}\n",
            color::paint(&label, origin_color(artifact.origin)),
            artifact.filename,
            if is_exception { " (not cached)" } else { "" }
        ));
    }
    let summary = match outcome {
        WarmOutcome::Cached => warm_summary(artifacts),
        _ => format!("{} ({})", warm_counts(artifacts), outcome.state()),
    };
    text.push_str(&format!("  Summary: {summary}\n"));
    text
}

/// Whether a warm left the file `path` in the cache. One it could not cache
/// (the cache is off, cannot be written, or refused it) names the build's
/// workspace, already removed; that may have been below the cache, so being
/// there is not enough.
///
/// # Arguments
///
/// * `path` - Where the warm says the file is
/// * `cache_dir` - The cache's directory
fn is_cached(path: &Path, cache_dir: &Path) -> bool {
    path.starts_with(cache_dir) && path.exists()
}

/// How much of a warm's artifacts the cache has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WarmOutcome {
    /// All of them.
    Cached,
    /// Some of them.
    Partly {
        /// How many the cache has.
        cached: usize,
        /// How many there are.
        total: usize,
    },
    /// None of them.
    NotCached,
}

impl WarmOutcome {
    /// The outcome of a warm of `total` artifacts, `missing` of which are not
    /// in the cache.
    fn of(total: usize, missing: usize) -> Self {
        if missing == 0 {
            Self::Cached
        } else if missing == total {
            Self::NotCached
        } else {
            Self::Partly {
                cached: total - missing,
                total,
            }
        }
    }

    /// What the summary starts with.
    fn title(self) -> &'static str {
        match self {
            Self::Cached => "Cache warmed",
            Self::Partly { .. } => "Cache partly warmed",
            Self::NotCached => "Cache not warmed",
        }
    }

    /// Where the artifacts are, as the summary has it in parentheses.
    fn state(self) -> String {
        match self {
            Self::Cached => "now cached".to_string(),
            Self::Partly { cached, total } => format!("{cached} of {total} cached"),
            Self::NotCached => "not cached".to_string(),
        }
    }
}

/// The one-line notice that the build rewrote the plugin's source version
/// to the requested `--ver` (WP Rocket / Imagify), colored; `None` when no
/// override happened.
///
/// # Arguments
///
/// * `result` - The build's output
fn version_override_line(result: &apvm_core::BuildOutput) -> Option<String> {
    let vo = result.version_override.as_ref()?;
    let msg = format!(
        "  Overrode source version {} → {} in {} ({})",
        vo.from,
        vo.to,
        vo.file,
        vo.sites.join(", ")
    );
    Some(color::paint(&msg, Color::Cyan))
}

/// What was built, escaped, for the summary's first line, in the form of
/// [`BuildOutput::description`](apvm_core::BuildOutput::description):
/// `branch 'develop' @ 3fb4102`, then ` (repo: <owner/repo>)` for another
/// repository ([`from_repo::suffix`], the `Reference:` line's helper),
/// except that a commit reference, whose description already shows its
/// SHA, gets no ` @ <sha>` again (`commit 3fb4102`, as [`reference_line`]
/// does).
///
/// # Arguments
///
/// * `result` - The build's output
fn summary_description(result: &apvm_core::BuildOutput) -> String {
    let reference = printable(&result.resolved_ref.detailed_description());
    let at = match result.resolved_ref.source {
        RefSource::Commit(_) => String::new(),
        _ => format!(" @ {}", printable(&result.commit_short)),
    };
    let repo = result.from_repo.as_deref().map(from_repo::suffix);
    format!("{reference}{at}{}", repo.unwrap_or_default())
}

/// One-line, human-readable form of a resolved reference for the pre-build
/// header, e.g. `branch 'develop' @ 3fb4102`, `tag 'v2.2.9' @ 2c3b49d`,
/// `PR #123 (branch: feature/x) @ abc1234`, or `release 'v2.3.0'`.
///
/// Mirrors the results summary's `description()` format. The short commit is
/// appended only when it adds information: a `commit` reference already shows
/// its SHA in the description, and a `release` carries no commit at this stage.
/// Control and invisible formatting characters are escaped
/// ([`printable`]): a branch or fork label comes from GitHub, so it could
/// otherwise reorder (U+202E) or recolor the terminal line. Names are also
/// cut ([`RefSource::description`]): a typed `release:<tag>` shows here
/// before the release is known to exist.
fn reference_line(resolved: &ResolvedRef) -> String {
    let description = printable(&resolved.detailed_description());
    match (&resolved.source, resolved.commit_sha.as_deref()) {
        (RefSource::Commit(_), _) | (_, None) => description,
        (_, Some(sha)) => {
            let short: String = sha.chars().take(7).collect();
            format!("{description} @ {short}")
        }
    }
}

/// The informational color for an artifact's provenance. Cache reuse is
/// expected/good news, so it is a neutral accent — not a warning color.
fn origin_color(origin: ArtifactOrigin) -> Color {
    match origin {
        ArtifactOrigin::Built => Color::Green,
        ArtifactOrigin::Cache => Color::Cyan,
        ArtifactOrigin::Downloaded => Color::Blue,
    }
}

/// One-line provenance summary for the delivered artifacts, e.g.
/// `all from cache`, `all built`, or `1 built, 2 from cache`.
fn source_summary(artifacts: &[ProducedArtifact]) -> String {
    let (mut built, mut cached, mut downloaded) = (0usize, 0usize, 0usize);
    for artifact in artifacts {
        match artifact.origin {
            ArtifactOrigin::Built => built += 1,
            ArtifactOrigin::Cache => cached += 1,
            ArtifactOrigin::Downloaded => downloaded += 1,
        }
    }
    let total = artifacts.len();
    if total == 0 {
        return "no artifacts".to_string();
    }
    if built == total {
        return "all built".to_string();
    }
    if cached == total {
        return "all from cache".to_string();
    }
    if downloaded == total {
        return "all downloaded".to_string();
    }
    let mut parts = Vec::new();
    if built > 0 {
        parts.push(format!("{built} built"));
    }
    if cached > 0 {
        parts.push(format!("{cached} from cache"));
    }
    if downloaded > 0 {
        parts.push(format!("{downloaded} downloaded"));
    }
    parts.join(", ")
}

/// The label shown for an artifact's provenance in a cache-warm summary.
///
/// It describes how the warm got the artifact: `reused` (already cached),
/// `built` (built to warm the cache), or `downloaded` (fetched from a release
/// to warm the cache).
fn warm_origin_label(origin: ArtifactOrigin) -> &'static str {
    match origin {
        ArtifactOrigin::Cache => "reused",
        ArtifactOrigin::Built => "built",
        ArtifactOrigin::Downloaded => "downloaded",
    }
}

/// One-line summary for a warm whose artifacts are all in the cache, e.g.
/// `already fully cached`, `2 built (now cached)`, or
/// `1 reused, 1 built (now cached)`.
///
/// When every artifact was `reused` the cache was already complete and the
/// warm was a no-op; otherwise the freshly built/downloaded artifacts are the
/// ones that were added.
fn warm_summary(artifacts: &[ProducedArtifact]) -> String {
    if artifacts.is_empty() {
        return "nothing to warm".to_string();
    }
    let reused = |artifact: &ProducedArtifact| artifact.origin == ArtifactOrigin::Cache;
    if artifacts.iter().all(reused) {
        // Everything was already present — the warm changed nothing.
        return "already fully cached".to_string();
    }
    format!("{} (now cached)", warm_counts(artifacts))
}

/// How many artifacts of a warm have each origin, e.g. `1 reused, 2 built`.
fn warm_counts(artifacts: &[ProducedArtifact]) -> String {
    let of = |origin| artifacts.iter().filter(|it| it.origin == origin).count();
    let counts = [
        ArtifactOrigin::Cache,
        ArtifactOrigin::Built,
        ArtifactOrigin::Downloaded,
    ]
    .map(|origin| (of(origin), warm_origin_label(origin)));
    let parts: Vec<String> = counts
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect();
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_args(git_ref: &str) -> BuildArgs {
        BuildArgs {
            source: SourceArgs {
                plugin: "test".to_string(),
                git_ref: git_ref.to_string(),
                version: None,
                variants: None,
                no_cache: false,
                license: None,
                no_license: false,
            },
            output: PathBuf::from("."),
            warm_cache: false,
            timeout: 3600,
            step_timeout: 1800,
            origin: OriginArgs {
                trust_fork: false,
                repo: None,
                uncommitted: false,
                from_repo: None,
            },
            container: BuildContainerArgs::default(),
        }
    }

    fn artifact(origin: ArtifactOrigin) -> ProducedArtifact {
        ProducedArtifact::new(None, PathBuf::from("/x.zip"), "x.zip".to_string(), 1)
            .with_origin(origin)
    }

    #[test]
    fn source_summary_all_one_kind() {
        assert_eq!(
            source_summary(&[artifact(ArtifactOrigin::Built)]),
            "all built"
        );
        assert_eq!(
            source_summary(&[artifact(ArtifactOrigin::Cache)]),
            "all from cache"
        );
        assert_eq!(
            source_summary(&[artifact(ArtifactOrigin::Downloaded)]),
            "all downloaded"
        );
    }

    #[test]
    fn source_summary_mixed_partial() {
        let mixed = [
            artifact(ArtifactOrigin::Built),
            artifact(ArtifactOrigin::Cache),
            artifact(ArtifactOrigin::Cache),
        ];
        assert_eq!(source_summary(&mixed), "1 built, 2 from cache");
    }

    #[test]
    fn source_summary_empty() {
        assert_eq!(source_summary(&[]), "no artifacts");
    }

    // =========================================================================
    // warm_origin_label / warm_summary — cache-warm provenance display
    // =========================================================================

    #[test]
    fn warm_origin_label_maps_each_origin() {
        assert_eq!(warm_origin_label(ArtifactOrigin::Cache), "reused");
        assert_eq!(warm_origin_label(ArtifactOrigin::Built), "built");
        assert_eq!(warm_origin_label(ArtifactOrigin::Downloaded), "downloaded");
    }

    #[test]
    fn warm_summary_all_reused_is_already_cached() {
        // Everything was already in the cache → the warm was a no-op.
        let all_cached = [
            artifact(ArtifactOrigin::Cache),
            artifact(ArtifactOrigin::Cache),
        ];
        assert_eq!(warm_summary(&all_cached), "already fully cached");
    }

    #[test]
    fn warm_summary_all_built_now_cached() {
        assert_eq!(
            warm_summary(&[artifact(ArtifactOrigin::Built)]),
            "1 built (now cached)"
        );
    }

    #[test]
    fn warm_summary_mixed_lists_each_and_marks_cached() {
        let mixed = [
            artifact(ArtifactOrigin::Cache),
            artifact(ArtifactOrigin::Built),
            artifact(ArtifactOrigin::Downloaded),
        ];
        assert_eq!(
            warm_summary(&mixed),
            "1 reused, 1 built, 1 downloaded (now cached)"
        );
    }

    #[test]
    fn warm_summary_empty() {
        assert_eq!(warm_summary(&[]), "nothing to warm");
    }

    /// The report of a warm of `branch 'develop' @ 3fb4102`, whose cache is a
    /// new directory.
    ///
    /// # Arguments
    ///
    /// * `artifacts` - The origin of each artifact, and whether its file is
    ///   in the cache
    fn report_of(artifacts: &[(ArtifactOrigin, bool)]) -> String {
        let dir = tempfile::tempdir().expect("temp dir");
        let cache = dir.path().join("cache");
        std::fs::create_dir(&cache).expect("cache");
        let mut output = output(None);
        output.result.artifacts = artifacts
            .iter()
            .enumerate()
            .map(|(i, &(origin, cached))| {
                let name = format!("{i}.zip");
                let path = cache.join(&name);
                if cached {
                    std::fs::write(&path, "x").expect("cached file");
                }
                ProducedArtifact::new(None, path, name, 1).with_origin(origin)
            })
            .collect();
        warm_report(&output, &cache)
    }

    #[test]
    fn warm_report_of_a_cached_build() {
        assert_eq!(
            report_of(&[
                (ArtifactOrigin::Cache, true),
                (ArtifactOrigin::Built, true),
                (ArtifactOrigin::Downloaded, true),
            ]),
            "Cache warmed: branch 'develop' @ 3fb4102\n\
             \x20 Commit:  3fb4102\n\
             \x20 Version: 3.20.0\n\
             \x20 Artifacts (now cached):\n\
             \x20   reused     0.zip\n\
             \x20   built      1.zip\n\
             \x20   downloaded 2.zip\n\
             \x20 Summary: 1 reused, 1 built, 1 downloaded (now cached)\n"
        );
        let reused = report_of(&[(ArtifactOrigin::Cache, true)]);
        assert!(reused.contains("  Artifacts (now cached):\n"), "{reused}");
        assert!(
            reused.ends_with("  Summary: already fully cached\n"),
            "{reused}"
        );
    }

    #[test]
    fn warm_report_of_a_build_that_is_not_in_the_cache() {
        assert_eq!(
            report_of(&[
                (ArtifactOrigin::Built, false),
                (ArtifactOrigin::Built, false),
                (ArtifactOrigin::Downloaded, false),
            ]),
            "Cache not warmed: branch 'develop' @ 3fb4102\n\
             \x20 Commit:  3fb4102\n\
             \x20 Version: 3.20.0\n\
             \x20 Artifacts (not cached):\n\
             \x20   built      0.zip\n\
             \x20   built      1.zip\n\
             \x20   downloaded 2.zip\n\
             \x20 Summary: 2 built, 1 downloaded (not cached)\n"
        );
    }

    #[test]
    fn warm_report_names_the_files_that_left_the_cache() {
        // A cache clean in another process, during the warm.
        assert_eq!(
            report_of(&[
                (ArtifactOrigin::Cache, false),
                (ArtifactOrigin::Built, true)
            ]),
            "Cache partly warmed: branch 'develop' @ 3fb4102\n\
             \x20 Commit:  3fb4102\n\
             \x20 Version: 3.20.0\n\
             \x20 Artifacts (1 of 2 cached):\n\
             \x20   reused     0.zip (not cached)\n\
             \x20   built      1.zip\n\
             \x20 Summary: 1 reused, 1 built (1 of 2 cached)\n"
        );
        // Not "already fully cached", although all of it was reused.
        let gone = report_of(&[(ArtifactOrigin::Cache, false)]);
        assert!(
            gone.ends_with("  Summary: 1 reused (not cached)\n"),
            "{gone}"
        );
    }

    #[test]
    fn warm_report_without_artifacts_misses_none() {
        let report = report_of(&[]);
        assert!(report.starts_with("Cache warmed: "), "{report}");
        assert!(report.ends_with("  Summary: nothing to warm\n"), "{report}");
    }

    #[test]
    fn warm_report_tells_a_version_override() {
        let mut output = output(None);
        output.version_override = Some(apvm_core::build::plugins::VersionOverride {
            file: "wp-rocket.php".to_string(),
            from: "3.19.0".to_string(),
            to: "3.20.0".to_string(),
            sites: vec!["header".to_string()],
        });
        let report = warm_report(&output, Path::new("/cache"));
        assert!(
            report.contains("Overrode source version 3.19.0 → 3.20.0 in wp-rocket.php (header)"),
            "{report}"
        );
    }

    // =========================================================================
    // --warm-cache CLI wiring (clap conflicts + redundant-value handling)
    // =========================================================================

    use clap::Parser;

    /// Test-only parser wrapper so we can exercise `BuildArgs` clap wiring
    /// (conflicts, defaults) exactly as the real `apvm build` subcommand does.
    #[derive(Parser)]
    struct WarmTestCli {
        #[command(flatten)]
        args: BuildArgs,
    }

    #[test]
    fn warm_cache_conflicts_with_no_cache() {
        // `--no-cache` bypasses reads and `--warm-cache` *is* a cache
        // operation — genuinely contradictory, so this stays a hard error.
        let res = WarmTestCli::try_parse_from([
            "apvm",
            "backwpup",
            "develop",
            "--warm-cache",
            "--no-cache",
        ]);
        assert!(res.is_err(), "--warm-cache must conflict with --no-cache");
    }

    #[test]
    fn warm_cache_accepts_explicit_output_as_redundant() {
        // An explicit output directory alongside --warm-cache is NOT a clap
        // error: it parses fine, is preserved on the struct (execute() is
        // what warns and ignores it — see `output_was_explicit` below), so a
        // typo'd or leftover output arg never blocks the warm.
        let cli =
            WarmTestCli::try_parse_from(["apvm", "backwpup", "develop", "./out", "--warm-cache"])
                .expect("--warm-cache with an explicit output directory must parse");
        assert!(cli.args.warm_cache);
        assert_eq!(cli.args.output, PathBuf::from("./out"));
    }

    #[test]
    fn trust_fork_is_off_by_default_and_combines_with_warm_cache() {
        let cli = WarmTestCli::try_parse_from(["apvm", "wp-rocket", "pr:9172"])
            .expect("a plain build must parse");
        assert!(
            !cli.args.origin.trust_fork,
            "fork PRs are asked about by default"
        );
        let cli = WarmTestCli::try_parse_from([
            "apvm",
            "wp-rocket",
            "pr:9172",
            "--warm-cache",
            "--trust-fork",
        ])
        .expect("--trust-fork with --warm-cache must parse");
        assert!(cli.args.origin.trust_fork && cli.args.warm_cache);
    }

    #[test]
    fn repo_conflicts_with_warm_cache_and_uncommitted_requires_repo() {
        let res = WarmTestCli::try_parse_from([
            "apvm",
            "wp-rocket",
            "HEAD",
            "--repo",
            ".",
            "--warm-cache",
        ]);
        let error = res.err().expect("--repo must conflict with --warm-cache");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        let res = WarmTestCli::try_parse_from(["apvm", "wp-rocket", "HEAD", "--uncommitted"]);
        let error = res.err().expect("--uncommitted must require --repo");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn repo_parses_with_uncommitted_output_and_trust_fork() {
        let cli = WarmTestCli::try_parse_from([
            "apvm",
            "wp-rocket",
            "HEAD",
            "./out",
            "--repo",
            "../src/wp-rocket",
            "--uncommitted",
            "--trust-fork",
            "--no-cache",
        ])
        .expect("a local build must parse");
        assert_eq!(
            cli.args.origin.repo,
            Some(PathBuf::from("../src/wp-rocket"))
        );
        assert!(cli.args.origin.uncommitted && cli.args.origin.trust_fork);
        assert_eq!(cli.args.output, PathBuf::from("./out"));
        let cli = WarmTestCli::try_parse_from(["apvm", "wp-rocket", "HEAD"])
            .expect("a registry build must parse");
        assert_eq!(cli.args.origin.repo, None);
        assert!(!cli.args.origin.uncommitted);
    }

    #[test]
    fn from_repo_conflicts_with_repo_and_warm_cache() {
        for extra in [&["--repo", "."][..], &["--warm-cache"]] {
            let argv: Vec<&str> = ["apvm", "wp-rocket", "pr:1", "--from-repo", "o/r"]
                .into_iter()
                .chain(extra.iter().copied())
                .collect();
            let error = WarmTestCli::try_parse_from(argv).err().expect("refused");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{extra:?}"
            );
        }
    }

    #[test]
    fn from_repo_parses_strictly_and_combines_with_trust_fork_and_no_cache() {
        let cli = WarmTestCli::try_parse_from([
            "apvm",
            "wp-rocket",
            "pr:1",
            "./out",
            "--from-repo",
            "Jay23606/wp-rocket.git",
            "--trust-fork",
            "--no-cache",
        ])
        .expect("parses");
        let repo = cli.args.origin.from_repo.as_ref().expect("a repository");
        assert_eq!(repo.full_name(), "Jay23606/wp-rocket");
        assert!(cli.args.origin.trust_fork && cli.args.no_cache);
        for value in ["https://github.com/o/r", "o", "o/r/x", "-o/r", "o/.", ""] {
            let flag = format!("--from-repo={value}");
            let error = WarmTestCli::try_parse_from(["apvm", "wp-rocket", "HEAD", &flag])
                .err()
                .expect("refused");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ValueValidation,
                "{value:?}"
            );
        }
    }

    #[test]
    fn a_from_repo_build_requests_the_typed_repository() {
        let mut args = build_args("pr:1");
        args.origin.from_repo = Some(GitHubRepo::parse("Jay23606/wp-rocket").expect("valid"));
        let job = args.job(&apvm_core::build::plugins::WpRocketBuilder, None);
        let request = args.build_request(&job, ForkApproval::Deny);
        assert_eq!(request.from_repo, args.origin.from_repo);
        assert_eq!(request.local, None);
        let plain = build_args("pr:1");
        let job = plain.job(&apvm_core::build::plugins::WpRocketBuilder, None);
        assert_eq!(
            plain.build_request(&job, ForkApproval::Deny).from_repo,
            None
        );
    }

    #[test]
    fn reference_suffix_names_the_local_clone_or_the_typed_repository() {
        let repo = GitHubRepo::parse("Jay23606/wp-rocket").expect("valid");
        assert_eq!(
            reference_suffix(None, Some(&repo)),
            " (repo: Jay23606/wp-rocket)"
        );
        assert_eq!(
            reference_suffix(Some(&local_origin(false)), None),
            " (local: /src/backwpup)"
        );
        assert_eq!(reference_suffix(None, None), "");
    }

    /// The `--repo` origin in these tests.
    fn local_origin(uncommitted: bool) -> LocalOrigin {
        LocalOrigin {
            repo_dir: PathBuf::from("/src/backwpup"),
            uncommitted,
        }
    }

    #[test]
    fn a_repo_build_requests_the_builders_default_variants_like_a_registry_build() {
        let builder = apvm_core::build::plugins::BackWPupBuilder;
        let defaults: Vec<String> = apvm_core::build::plugins::Builder::default_variants(&builder)
            .iter()
            .map(|v| v.to_string())
            .collect();
        assert!(!defaults.is_empty(), "BackWPup has default variants");
        let args = build_args("HEAD");
        let registry = args.build_request(&args.job(&builder, None), ForkApproval::Deny);
        let job = args.job(&builder, Some(local_origin(true)));
        let request = args.build_request(&job, ForkApproval::Deny);
        assert_eq!(request.variants, defaults);
        assert_eq!(request.variants, registry.variants);
        assert_eq!(
            request.local,
            Some(apvm_core::LocalSource::new("/src/backwpup").uncommitted(true))
        );
        assert_eq!(registry.local, None);
        // Explicit variants win for both alike.
        let mut args = build_args("HEAD");
        args.variants = Some(vec!["pro-de".to_string()]);
        let job = args.job(&builder, Some(local_origin(false)));
        assert_eq!(
            args.build_request(&job, ForkApproval::Deny).variants,
            ["pro-de"]
        );
    }

    /// The limits of `build` and `step` seconds.
    fn limits(build: u64, step: u64) -> BuildLimits {
        BuildLimits {
            build: Some(Duration::from_secs(build)),
            step: Some(Duration::from_secs(step)),
        }
    }

    /// Both requests of `args`, a build's and a warm's, under `approval`:
    /// their time limits.
    fn requested_limits(args: &BuildArgs, approval: ForkApproval) -> [BuildLimits; 2] {
        let job = args.job(&apvm_core::build::plugins::WpRocketBuilder, None);
        [
            args.build_request(&job, approval.clone()).limits,
            args.warm_request(&job, approval).limits,
        ]
    }

    /// `apvm build wp-rocket develop <options>`.
    fn parse_build(options: &[&str]) -> std::result::Result<BuildArgs, clap::Error> {
        let args = ["apvm", "wp-rocket", "develop"].iter().chain(options);
        WarmTestCli::try_parse_from(args).map(|cli| cli.args)
    }

    #[test]
    fn the_time_limits_reach_builds_and_warms() {
        for (options, expected) in [
            (&[][..], BuildLimits::default()),
            (&["--timeout", "7200"], limits(7200, 1800)),
            (&["--step-timeout", "60"], limits(3600, 60)),
            // The bounds; a step limit above the build limit is allowed.
            (
                &["--timeout", "1", "--step-timeout", "86400"],
                limits(1, 86_400),
            ),
        ] {
            let args = parse_build(options).expect("valid limits");
            assert_eq!(
                requested_limits(&args, ForkApproval::Deny),
                [expected; 2],
                "{options:?}"
            );
        }
    }

    #[test]
    fn a_time_limit_is_a_whole_number_of_seconds_up_to_a_day() {
        let huge = "9".repeat(40);
        for option in ["--timeout", "--step-timeout"] {
            for value in ["0", "86401", &huge, "1.5", "30m", "-1", "", "none"] {
                let typed = format!("{option}={value}");
                let error = parse_build(&[&typed]).expect_err(&typed);
                assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
                let text = error.to_string();
                assert!(text.contains(option), "{typed}: {text}");
                assert!(text.contains("seconds from 1 to 86400 (24 h)"), "{text}");
            }
        }
    }

    #[tokio::test]
    async fn an_attempt_after_an_approval_has_the_full_time_limits() {
        let args = parse_build(&["--timeout", "120", "--step-timeout", "60"]).expect("valid");
        let seen = std::cell::RefCell::new(Vec::new());
        let mut yes = |_: &str| Ok(Some(true));
        let terms = approval::Terms {
            trust: false,
            registry: "wp-media/wp-rocket",
            advisor: &Advisor::warn_only(),
            told: None,
        };
        let result = approval::run_approved(terms, &mut yes, |approval, _| {
            let refused = approval == ForkApproval::Deny;
            seen.borrow_mut().push(requested_limits(&args, approval));
            async move {
                if refused {
                    return Err(apvm_core::Error::ForkNotApproved {
                        pr: 7,
                        head_repo: None,
                        head_label: None,
                        commit: Some("c".repeat(40)),
                        in_container: false,
                    });
                }
                Ok(())
            }
        });
        result.await.expect("built once approved");
        assert_eq!(seen.into_inner(), [[limits(120, 60); 2]; 2]);
    }

    /// The license `reseller`, with a key that is none.
    fn reseller() -> License {
        License::new("reseller", "qa@example.test", "fakekey1").expect("valid")
    }

    #[test]
    fn a_license_combines_with_every_source_but_not_with_warm_cache() {
        for options in [
            &["--license", "reseller"][..],
            &["--license", "reseller", "--no-cache", "--trust-fork"],
            &["--license", "reseller", "--repo", ".", "--uncommitted"],
            &["--license", "reseller", "--from-repo", "o/r"],
        ] {
            let args = parse_build(options).expect("valid");
            assert_eq!(args.license.as_deref(), Some("reseller"), "{options:?}");
        }
        assert_eq!(parse_build(&[]).expect("valid").license, None);
        let error = parse_build(&["--license", "x", "--warm-cache"]).expect_err("refused");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn no_license_combines_with_everything_but_a_license() {
        for options in [
            &["--no-license"][..],
            &["--no-license", "--warm-cache"],
            &["--no-license", "--no-cache", "--repo", ".", "--uncommitted"],
            &["--no-license", "--from-repo", "o/r", "--trust-fork"],
        ] {
            let args = parse_build(options).expect("valid");
            assert!(args.no_license, "{options:?}");
            assert_eq!(args.license, None, "{options:?}");
        }
        assert!(!parse_build(&[]).expect("valid").no_license);
        let error = parse_build(&["--no-license", "--license", "x"]).expect_err("refused");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn a_container_combines_with_every_option_but_its_opposite() {
        for options in [
            &["out", "--ver", "1.2", "--variants", "free,pro-en"][..],
            &["--no-cache", "--timeout", "60", "--step-timeout", "30"],
            &["--warm-cache", "--no-license", "--trust-fork"],
            &["--license", "reseller"],
            &["--repo", ".", "--uncommitted", "--trust-fork"],
            &["--from-repo", "o/r"],
        ] {
            for (option, asked) in [
                (None, (false, false)),
                (Some("--container"), (true, false)),
                (Some("--no-container"), (false, true)),
            ] {
                let options: Vec<&str> = options.iter().copied().chain(option).collect();
                let args = parse_build(&options).expect("valid").container;
                let found = (args.container, args.no_container);
                assert_eq!(found, asked, "{options:?}");
            }
        }
        let both = parse_build(&["--no-container", "--container"]).expect_err("refused");
        assert_eq!(both.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn every_attempt_of_a_build_and_a_warm_requests_the_same_container() {
        let args = build_args("pr:1");
        let builder = &apvm_core::build::plugins::WpRocketBuilder;
        let podman = apvm_core::ContainerRequest::new();
        let podman = podman.engine(Some(apvm_core::container::Kind::Podman));
        for request in [None, Some(podman)] {
            let job = Job {
                placed: Placed {
                    request: request.clone(),
                    is_nested: false,
                },
                ..args.job(builder, None)
            };
            for approval in [ForkApproval::Deny, ForkApproval::Commit("abc".into())] {
                let build = args.build_request(&job, approval.clone());
                assert_eq!(build.container, request);
                assert_eq!(args.warm_request(&job, approval).container, request);
            }
        }
    }

    #[test]
    fn both_summaries_name_the_container_after_the_version() {
        let mut built = output(None);
        let texts = |built: &apvm_core::BuildOutput| {
            [build_summary(built), warm_report(built, Path::new("/c"))]
        };
        let plain = texts(&built);
        built.container = Some(apvm_core::ContainerOrigin::default());
        let version = "  Version: 3.20.0\n";
        let named = format!("{version}  Container: yes\n");
        for (text, plain) in texts(&built).iter().zip(plain) {
            assert!(!plain.contains("Container"), "{plain}");
            assert_eq!(*text, plain.replace(version, &named));
        }
    }

    #[test]
    fn every_attempt_of_a_build_requests_the_same_license() {
        let args = build_args("pr:1");
        let builder = &apvm_core::build::plugins::WpRocketBuilder;
        assert_eq!(args.job(builder, None).license, None);
        let job = Job {
            license: Some(reseller()),
            ..args.job(builder, None)
        };
        for approval in [ForkApproval::Deny, ForkApproval::Commit("abc".into())] {
            let request = args.build_request(&job, approval);
            assert_eq!(request.license, Some(reseller()));
        }
    }

    #[test]
    fn the_license_file_is_read_only_for_a_license() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("licenses.json");
        let registry = ProjectRegistry::with_known_projects();
        let looked_up = |plugin: &str, name: Option<&str>| {
            let mut args = build_args("develop");
            args.source.plugin = plugin.into();
            args.license = name.map(Into::into);
            let found = args.stored_license(&registry, &file);
            found.map_err(|error| error.to_string())
        };
        std::fs::write(&file, "broken").expect("file");
        assert_eq!(looked_up("wp-rocket", None), Ok(None));
        let error = looked_up("wp-rocket", Some("reseller")).expect_err("broken");
        assert!(error.contains("license file"), "{error}");

        std::fs::remove_file(&file).expect("removed");
        let store = apvm_core::LicenseStore::new(&file);
        store.add(reseller(), false).expect("stored");
        let found = looked_up("wp-rocket", Some(" reseller "));
        assert_eq!(found, Ok(Some(reseller())));
        for unknown in ["fakekey1", ""] {
            let error = looked_up("wp-rocket", Some(unknown)).expect_err("unknown");
            assert_eq!(error, "no license has that name (stored: reseller)");
        }
        for plugin in ["imagify", "backwpup"] {
            let error = looked_up(plugin, Some("reseller")).expect_err("not supported");
            let expected = format!("'{plugin}' takes no license: only wp-rocket does");
            assert_eq!(error, expected);
        }
    }

    #[test]
    fn everything_typed_is_searched_for_a_key() {
        let registry = ProjectRegistry::with_known_projects();
        let typed = |line: &[&str]| -> Vec<(&'static str, String)> {
            let args = parse_build(line).expect("valid");
            let typed = [args.source.typed(&registry), args.origin.typed()].concat();
            let text = |(name, value): Typed| (name, value.into_string().expect("UTF-8"));
            typed.into_iter().map(text).collect()
        };
        // `parse_build` starts with a plugin and a reference.
        let first = typed(&[]);
        assert_eq!(first.last().expect("a reference").0, "<GIT_REF>");
        let more = |line: &[&str]| typed(line).split_off(first.len());
        let as_typed = |pairs: &[(&'static str, &str)]| -> Vec<(&'static str, String)> {
            pairs
                .iter()
                .map(|(name, it)| (*name, it.to_string()))
                .collect()
        };
        assert_eq!(
            more(&[
                "--ver",
                "v",
                "--variants",
                "a,b",
                "--repo",
                "dir/x",
                "--uncommitted"
            ]),
            as_typed(&[
                ("--ver", "v"),
                ("--variants", "a"),
                ("--variants", "b"),
                ("--repo", "dir/x"),
            ])
        );
        assert_eq!(
            more(&["--from-repo", "o/r", "--no-cache", "--trust-fork"]),
            as_typed(&[("--from-repo", "o/r")])
        );
        let all = parse_build(&["out", "--repo", "x"]).expect("valid");
        let all = all.typed(&registry).into_iter().map(|(name, _)| name);
        let all: Vec<_> = all.skip(first.len() - 1).collect();
        assert_eq!(all, ["<GIT_REF>", "--repo", "[OUTPUT]"]);
        // Only a plugin nobody knows can be a key.
        let mut args = build_args("develop").source;
        args.plugin = "wp-rocket".into();
        assert_eq!(args.typed(&registry), [("<GIT_REF>", "develop".into())]);
        args.plugin = "x".into();
        assert_eq!(args.typed(&registry)[0], ("<PLUGIN>", "x".into()));
    }

    #[test]
    fn build_summary_names_the_license_after_the_version() {
        let mut built = output(None);
        let plain = build_summary(&built);
        assert!(!plain.contains("License"), "{plain}");
        built.license = Some("reseller".into());
        let version = "  Version: 3.20.0\n";
        let expected = plain.replace(version, &format!("{version}  License: reseller\n"));
        assert_eq!(build_summary(&built), expected);
    }

    #[test]
    fn a_zip_with_a_license_is_warned_of_once() {
        let notes = BuildNotes::default();
        let view = View {
            verbose: false,
            notes: Some(notes.clone()),
            all_terminals: false,
        };
        let mut built = output(None);
        view.warn_of_key(&built);
        assert_eq!(notes.take(true), []);
        built.license = Some("reseller".into());
        view.warn_of_key(&built);
        let kept = notes.take(true);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, "license_in_zip");
        let told = "The zip holds the key of license 'reseller': do not share it.";
        assert_eq!(kept[0].message, told);
    }

    #[test]
    fn build_request_carries_the_approval_and_no_cache() {
        let mut args = build_args("HEAD");
        args.no_cache = true;
        let job = args.job(
            &apvm_core::build::plugins::WpRocketBuilder,
            Some(local_origin(false)),
        );
        let request = args.build_request(&job, ForkApproval::Commit("abc".to_string()));
        assert_eq!(
            request.fork_approval,
            ForkApproval::Commit("abc".to_string())
        );
        assert!(request.no_cache);
        assert_eq!(request.git_ref, "HEAD");
        assert!(request.output_dir.is_absolute());
    }

    #[test]
    fn the_output_has_the_same_form_whether_it_exists_or_not() {
        let dir = tempfile::tempdir().expect("a folder");
        let base = usual_path::canonicalize(dir.path()).expect("its real path");
        let mut args = build_args("HEAD");
        args.output = base.join("out");
        assert_eq!(args.absolute_output(), base.join("out"));
        std::fs::create_dir(&args.output).expect("out");
        assert_eq!(args.absolute_output(), base.join("out"));
    }

    #[test]
    fn warm_cache_alone_parses_with_defaulted_output() {
        let cli = WarmTestCli::try_parse_from(["apvm", "backwpup", "develop", "--warm-cache"])
            .expect("--warm-cache with a defaulted output must parse");
        assert!(cli.args.warm_cache);
        assert!(!cli.args.no_cache);
        assert_eq!(cli.args.output, PathBuf::from("."));
    }

    #[test]
    fn build_accepts_explicit_output_without_warm_cache() {
        let cli = WarmTestCli::try_parse_from(["apvm", "backwpup", "develop", "./out"])
            .expect("a normal build accepts an output directory");
        assert!(!cli.args.warm_cache);
        assert_eq!(cli.args.output, PathBuf::from("./out"));
    }

    // =========================================================================
    // output_was_explicit — drives the "ignored with --warm-cache" note
    // =========================================================================

    #[test]
    fn output_was_explicit_false_for_defaulted_output() {
        // Mirrors what clap leaves on the struct when --output/[OUTPUT] is
        // omitted (default_value = ".").
        assert!(!build_args("develop").output_was_explicit());
    }

    #[test]
    fn output_was_explicit_true_for_a_custom_path() {
        let mut args = build_args("develop");
        args.output = PathBuf::from("./dist");
        assert!(args.output_was_explicit());
    }

    #[test]
    fn output_was_explicit_false_when_user_types_the_default_literally() {
        // Known, accepted false-negative: typing "." explicitly is
        // indistinguishable from the default and produces identical behavior
        // either way, so no warning is expected here.
        let mut args = build_args("develop");
        args.output = PathBuf::from(".");
        assert!(!args.output_was_explicit());
    }

    // =========================================================================
    // version_ignored / variants_ignored — drive both the "ignored" warning
    // AND whether the pre-build header echoes the (unhonored) parameter.
    // =========================================================================

    /// Minimal builder with an embedded version, standing in for a plugin
    /// whose version always comes from source (no real registered builder is
    /// `Embedded` since WP Rocket/Imagify moved to `Optional`).
    struct EmbeddedTestBuilder;

    impl apvm_core::build::plugins::Builder for EmbeddedTestBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Embedded
        }
        fn setup_commands(&self) -> Vec<apvm_core::build::progress::BuildStep> {
            vec![]
        }
        fn build_commands(
            &self,
            _: &apvm_core::build::BuildContext,
            _: &str,
            _: &[&str],
        ) -> Vec<apvm_core::build::progress::BuildStep> {
            vec![]
        }
        fn artifacts(
            &self,
            _: &apvm_core::build::BuildContext,
            _: &str,
            _: &[&str],
        ) -> apvm_core::Result<Vec<apvm_core::build::plugins::BuildArtifact>> {
            Ok(vec![])
        }
    }

    #[test]
    fn version_ignored_true_only_when_version_passed_and_embedded() {
        let mut args = build_args("develop");
        args.version = Some("1.2.3".to_string());
        assert!(
            args.version_ignored(&EmbeddedTestBuilder),
            "a passed version must be ignored for an Embedded builder"
        );
    }

    #[test]
    fn version_ignored_false_when_no_version_passed() {
        // Embedded, but nothing was passed to ignore in the first place.
        assert!(!build_args("develop").version_ignored(&EmbeddedTestBuilder));
    }

    #[test]
    fn version_ignored_false_for_optional_builders() {
        // WP Rocket / Imagify are Optional (post-checkout override), so a
        // passed version is honored, not ignored.
        let mut args = build_args("develop");
        args.version = Some("3.99.0".to_string());
        assert!(!args.version_ignored(&apvm_core::build::plugins::WpRocketBuilder));
        assert!(!args.version_ignored(&apvm_core::build::plugins::ImagifyBuilder));
    }

    #[test]
    fn version_ignored_false_for_required_builder() {
        // BackWPup's build uses the version — passing one is honored, not ignored.
        let mut args = build_args("develop");
        args.version = Some("5.1.0".to_string());
        assert!(!args.version_ignored(&apvm_core::build::plugins::BackWPupBuilder));
    }

    #[test]
    fn variants_ignored_true_for_single_variant_builders() {
        // WP Rocket and Imagify have no variants to select between.
        let mut args = build_args("develop");
        args.variants = Some(vec!["free".to_string()]);
        assert!(args.variants_ignored(&apvm_core::build::plugins::WpRocketBuilder));
        assert!(args.variants_ignored(&apvm_core::build::plugins::ImagifyBuilder));
    }

    #[test]
    fn variants_ignored_false_when_no_variants_passed() {
        let args = build_args("develop");
        assert!(!args.variants_ignored(&apvm_core::build::plugins::ImagifyBuilder));
    }

    #[test]
    fn variants_ignored_false_for_multi_variant_builder() {
        let mut args = build_args("develop");
        args.variants = Some(vec!["free".to_string(), "pro-en".to_string()]);
        assert!(!args.variants_ignored(&apvm_core::build::plugins::BackWPupBuilder));
    }

    // =========================================================================
    // reference_line — pre-build resolved-reference display
    // =========================================================================

    fn resolved(source: RefSource, git_ref: &str, commit: Option<&str>) -> ResolvedRef {
        ResolvedRef {
            input: git_ref.to_string(),
            source,
            git_ref: git_ref.to_string(),
            commit_sha: commit.map(str::to_string),
            fork: None,
        }
    }

    #[test]
    fn reference_line_branch_with_commit_appends_short_sha() {
        let r = resolved(
            RefSource::Branch("develop".into()),
            "develop",
            Some("3fb4102e5967d1a088916fc8f70e8034765b8455"),
        );
        assert_eq!(reference_line(&r), "branch 'develop' @ 3fb4102");
    }

    #[test]
    fn reference_line_tag_with_commit_appends_short_sha() {
        let r = resolved(
            RefSource::Tag("v2.2.9".into()),
            "v2.2.9",
            Some("2c3b49d0000000000000000000000000000000a"),
        );
        assert_eq!(reference_line(&r), "tag 'v2.2.9' @ 2c3b49d");
    }

    #[test]
    fn reference_line_commit_does_not_duplicate_sha() {
        // The commit description already contains the short SHA — no " @ ..." suffix.
        let r = resolved(
            RefSource::Commit("a1b2c3d4e5f6".into()),
            "a1b2c3d4e5f6",
            Some("a1b2c3d4e5f6"),
        );
        assert_eq!(reference_line(&r), "commit a1b2c3d");
    }

    #[test]
    fn reference_line_release_without_commit() {
        let r = resolved(RefSource::Release("v2.3.0".into()), "v2.3.0", None);
        assert_eq!(reference_line(&r), "release 'v2.3.0'");
    }

    #[test]
    fn reference_line_cuts_and_escapes_a_typed_release_tag() {
        // `release:<tag>` is shown before the release is known to exist.
        let flood = "r".repeat(5_000);
        let r = resolved(RefSource::Release(flood.clone()), &flood, None);
        let cut = "r".repeat(apvm_core::git::MAX_SHOWN_REF_CHARS);
        assert_eq!(reference_line(&r), format!("release '{cut}…'"));
        let r = resolved(RefSource::Release("v1\u{1b}[31m".into()), "v1", None);
        assert_eq!(reference_line(&r), "release 'v1\\u{1b}[31m'");
    }

    #[test]
    fn verbose_and_spinner_reference_lines_end_with_the_suffix() {
        let event = BuildEvent::ReferenceResolved {
            resolved: resolved(
                RefSource::Branch("develop".into()),
                "develop",
                Some("c45bc8f0"),
            ),
        };
        assert_eq!(
            verbose_line(&event, " (local: /src/wpr)").as_deref(),
            Some("Reference: branch 'develop' @ c45bc8f (local: /src/wpr)")
        );
        assert_eq!(
            verbose_line(&event, "").as_deref(),
            Some("Reference: branch 'develop' @ c45bc8f")
        );
        assert_eq!(
            spinner_reference("branch 'develop' @ c45bc8f", " (local: /src/wpr)"),
            "  Reference: branch 'develop' @ c45bc8f (local: /src/wpr)"
        );
        assert_eq!(spinner_reference("tag 'v1'", ""), "  Reference: tag 'v1'");
    }

    #[test]
    fn verbose_lines_keep_their_format_and_skip_silent_events() {
        let warning = BuildEvent::Warning("w".into());
        assert_eq!(verbose_line(&warning, " (x)").as_deref(), Some("  ⚠ w"));
        let failed = BuildEvent::BuildFailed { reason: "r".into() };
        assert_eq!(verbose_line(&failed, "").as_deref(), Some("[FAIL] r"));
        let output = BuildEvent::CommandOutput {
            stream: apvm_core::build::progress::OutputStream::Stdout,
            line: "l".into(),
        };
        assert_eq!(verbose_line(&output, "").as_deref(), Some("  [stdout] l"));
    }

    #[test]
    fn spinner_event_prints_the_cut_reference_line() {
        // The spinner path (`apvm build`, `wp install`'s build) shares the line.
        let flood = "r".repeat(5_000);
        let event = BuildEvent::ReferenceResolved {
            resolved: resolved(RefSource::Release(flood.clone()), &flood, None),
        };
        let printed = std::cell::RefCell::new(Vec::new());
        spinner_event(&ProgressBar::hidden(), &event, &|line| {
            printed.borrow_mut().push(line.to_string())
        });
        let cut = "r".repeat(apvm_core::git::MAX_SHOWN_REF_CHARS);
        assert_eq!(printed.into_inner(), [format!("release '{cut}…'")]);
    }

    #[test]
    fn reference_line_pr_includes_branch_and_commit() {
        let r = resolved(
            RefSource::PullRequest(123),
            "feature/x",
            Some("abc1234def56"),
        );
        assert_eq!(reference_line(&r), "PR #123 (branch: feature/x) @ abc1234");
    }

    #[test]
    fn reference_line_fork_pr_shows_the_fork_label() {
        let r = ResolvedRef {
            fork: Some(apvm_core::ForkInfo {
                head_repo: Some("mauroTabsSpaces/imagify-plugin".into()),
                head_label: Some("mauroTabsSpaces:develop".into()),
                trusted_owner: false,
            }),
            ..resolved(
                RefSource::PullRequest(1177),
                "mauroTabsSpaces:develop",
                Some("a219de9f00000000000000000000000000000000"),
            )
        };
        assert_eq!(
            reference_line(&r),
            "PR #1177 (fork: mauroTabsSpaces:develop) @ a219de9"
        );
    }

    #[test]
    fn reference_line_escapes_bidi_and_control_characters_in_labels() {
        let label = "evil:fix\u{202e}gpj.exe\u{1b}[31m";
        let r = ResolvedRef {
            fork: Some(apvm_core::ForkInfo {
                head_repo: Some("evil/repo".into()),
                head_label: Some(label.into()),
                trusted_owner: false,
            }),
            ..resolved(
                RefSource::PullRequest(7),
                label,
                Some("a219de9f00000000000000000000000000000000"),
            )
        };
        let line = reference_line(&r);
        assert!(
            !line.contains('\u{202e}') && !line.contains('\u{1b}'),
            "{line:?}"
        );
        assert_eq!(
            line,
            "PR #7 (fork: evil:fix\\u{202e}gpj.exe\\u{1b}[31m) @ a219de9"
        );
    }

    /// A built output of `branch 'develop' @ 3fb4102` with one artifact,
    /// from `local` when set.
    fn output(local: Option<LocalOrigin>) -> apvm_core::BuildOutput {
        let sha = "3fb4102e5967d1a088916fc8f70e8034765b8455";
        apvm_core::BuildOutput {
            result: apvm_core::build::BuildResult::new(
                vec![artifact(ArtifactOrigin::Built)],
                PathBuf::from("/out"),
                "3.20.0".to_string(),
                vec![],
            ),
            resolved_ref: resolved(RefSource::Branch("develop".into()), "develop", Some(sha)),
            commit: sha.to_string(),
            commit_short: "3fb4102".to_string(),
            branch: "develop".to_string(),
            version_override: None,
            local,
            from_repo: None,
            license: None,
            container: None,
        }
    }

    #[test]
    fn build_summary_of_a_local_build_names_the_repo_and_is_not_cached() {
        let text = build_summary(&output(Some(local_origin(true))));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "Build complete: branch 'develop' @ 3fb4102 (local: /src/backwpup, + uncommitted changes)"
        );
        assert_eq!(lines.last(), Some(&"  Source: not cached (local build)"));
        let text = build_summary(&output(Some(local_origin(false))));
        assert!(
            text.starts_with("Build complete: branch 'develop' @ 3fb4102 (local: /src/backwpup)\n"),
            "{text}"
        );
    }

    #[test]
    fn build_summary_of_a_commit_shows_its_sha_once() {
        let mut built = output(Some(local_origin(false)));
        built.resolved_ref = resolved(
            RefSource::Commit(built.commit.clone()),
            &built.commit.clone(),
            Some(&built.commit.clone()),
        );
        let text = build_summary(&built);
        assert_eq!(
            text.lines().next(),
            Some("Build complete: commit 3fb4102 (local: /src/backwpup)")
        );
    }

    #[test]
    fn build_summary_of_a_from_repo_build_names_the_canonical_repo_and_is_not_cached() {
        let mut built = output(None);
        built.from_repo = Some("jay23606/wp-rocket".to_string());
        let text = build_summary(&built);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "Build complete: branch 'develop' @ 3fb4102 (repo: jay23606/wp-rocket)"
        );
        assert_eq!(
            lines.last(),
            Some(&"  Source: not cached (other repository)")
        );
        // A commit reference keeps the repository (its SHA shown once).
        built.resolved_ref = resolved(
            RefSource::Commit(built.commit.clone()),
            &built.commit.clone(),
            Some(&built.commit.clone()),
        );
        assert_eq!(
            build_summary(&built).lines().next(),
            Some("Build complete: commit 3fb4102 (repo: jay23606/wp-rocket)")
        );
    }

    #[test]
    fn build_summary_of_a_registry_build_is_unchanged() {
        let text = build_summary(&output(None));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Build complete: branch 'develop' @ 3fb4102");
        assert_eq!(lines.last(), Some(&"  Source: all built"));
    }

    #[test]
    fn test_normalize_ref_hash_pr() {
        assert_eq!(build_args("#123").normalize_ref(), "123");
        assert_eq!(build_args("#1").normalize_ref(), "1");
        assert_eq!(build_args("#99999").normalize_ref(), "99999");
    }

    #[test]
    fn test_normalize_ref_bare_number() {
        // Bare numbers pass through — library auto-detects as PR
        assert_eq!(build_args("123").normalize_ref(), "123");
        assert_eq!(build_args("1").normalize_ref(), "1");
        assert_eq!(build_args("99999").normalize_ref(), "99999");
    }

    #[test]
    fn test_normalize_ref_passthrough() {
        // Branches
        assert_eq!(build_args("develop").normalize_ref(), "develop");
        assert_eq!(build_args("feature/foo").normalize_ref(), "feature/foo");

        // Already prefixed
        assert_eq!(build_args("pr:123").normalize_ref(), "pr:123");
        assert_eq!(build_args("tag:v1.0.0").normalize_ref(), "tag:v1.0.0");
        assert_eq!(build_args("branch:main").normalize_ref(), "branch:main");
        assert_eq!(build_args("commit:abc123").normalize_ref(), "commit:abc123");

        // Tags
        assert_eq!(build_args("v1.0.0").normalize_ref(), "v1.0.0");

        // Commits
        assert_eq!(build_args("abc1234").normalize_ref(), "abc1234");
    }

    #[test]
    fn test_normalize_ref_edge_cases() {
        // Hash with non-numeric part (not a PR)
        assert_eq!(build_args("#abc").normalize_ref(), "#abc");

        // Empty after hash
        assert_eq!(build_args("#").normalize_ref(), "#");

        // Mixed content
        assert_eq!(build_args("123abc").normalize_ref(), "123abc");
    }
}
