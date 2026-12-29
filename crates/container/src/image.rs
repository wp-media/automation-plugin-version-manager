//! The images builds run in: what is missing of them, what they cost, and how
//! they are made.
//!
//! ```text
//! pinned Alpine ─ base.sh ─────────────▶ base ─┐
//! pinned PHP ─ php-out.sh ─ a tar ─▶ php-in.sh ─┴▶ the image of that PHP
//! ```
//!
//! Every arrow is a container ([`Held`]) in which a script runs and which is
//! then committed: that leaves no build cache, which `docker build` does, and
//! works the same in both engines. A pinned image is removed as soon as it
//! was used, and before the last image has its name: once that is there,
//! nobody would look for what a killed apvm left.
//!
//! Two apvm may make the same image at the same time. Nothing locks: the
//! later one's name stays, and what the other made is removed.

pub(crate) mod calls;
mod cost;
pub(crate) mod recipe;
mod space;
pub(crate) mod tidy;

use std::fmt;
use std::fs::File;
use std::io::Seek;
use std::process::Output;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::process::Command;

use self::calls::{KEPT, to_its_end};
pub use self::cost::Cost;
use self::recipe::{BASE, DONE, PHP_IN, PHP_OUT, Part, Proxy, READY};
use crate::engine::{CUT_OFF, message};
use crate::error::ImageCause;
use crate::held::{self, Held};
use crate::shown::Shown;
use crate::{Engine, Error, Php, Result};

/// How long the container of a step may take to start.
const START_LIMIT: Duration = Duration::from_secs(60);

/// The largest PHP, as a tar, that is taken: they have 24 to 40 MB.
const MOST_PHP: u64 = 256 * 1024 * 1024;

/// The names of listed images, one per line.
const NAMES: &str = "{{.Repository}}:{{.Tag}}";

/// An image that is there: [`Engine::image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image(String);

impl Image {
    /// Its name, for the engine's `run`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0
    }
}

/// [`Image::name`].
impl fmt::Display for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Engine {
    /// What [`Self::image`] would have to make, and what that costs. To be
    /// told before it is called. Downloads and changes nothing.
    ///
    /// # Arguments
    ///
    /// * `php` - The PHP of the image
    ///
    /// # Returns
    ///
    /// `None` if the image is there. A cost is one there is room for, so that
    /// nobody is told of an image that is not made then.
    ///
    /// # Errors
    ///
    /// - [`Error::NotRunning`] when the engine does not answer
    /// - [`Error::DiskFull`] as for [`Self::image`]
    pub async fn missing(&self, php: Php) -> Result<Option<Cost>> {
        let cost = Cost::of_all(self.kind(), &missing_parts(self, php).await?);
        if let Some(cost) = cost {
            ensure_room(self, cost).await?;
        }
        Ok(cost)
    }

    /// The image with a PHP. What is missing of it is made, which needs the
    /// internet, root in a container, and some seconds. Nothing but the
    /// images is left behind.
    ///
    /// Drop it, and the container it works in ends. A download or a commit
    /// that has begun goes on, a minute at most: engines do not clean up after
    /// half of one. The next time an image is made it is used or removed.
    /// Nothing limits it when apvm itself was killed: then it ends with the
    /// engine's own limits, and a download that stalls may take many minutes.
    ///
    /// # Arguments
    ///
    /// * `php` - The PHP
    ///
    /// # Errors
    ///
    /// - [`Error::NotRunning`] when the engine does not answer
    /// - [`Error::DiskFull`] when its disk is on this machine and has no room
    ///   for it; then nothing was downloaded
    /// - [`Error::Image`] when it cannot be made
    pub async fn image(&self, php: Php) -> Result<Image> {
        let image = Image(Part::Php(php).name());
        let missing = missing_parts(self, php).await?;
        if let Some(cost) = Cost::of_all(self.kind(), &missing) {
            ensure_room(self, cost).await?;
            let making = Making::new(self, php);
            let made = making.all(&missing).await;
            tidy::tidy(self, &making.commits()).await;
            made?;
        }
        Ok(image)
    }
}

/// Refuses an image that the engine's disk has no room for, also without what
/// earlier ones left, which goes then.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `cost` - What the image costs
///
/// # Errors
///
/// [`Error::DiskFull`].
async fn ensure_room(engine: &Engine, cost: Cost) -> Result<()> {
    if space::check(engine, cost).await.is_ok() {
        return Ok(());
    }
    // What earlier ones left may be all that is in the way
    tidy::make_room(engine).await;
    space::check(engine, cost).await
}

/// What has to be made for a PHP, in that order.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `php` - The PHP
///
/// # Errors
///
/// [`Error::NotRunning`].
async fn missing_parts(engine: &Engine, php: Php) -> Result<Vec<Part>> {
    let there = there(engine).await?;
    let is_missing = |part: &Part| !there.contains(&part.name());
    if !is_missing(&Part::Php(php)) {
        return Ok(Vec::new());
    }
    let parts = [Part::Base, Part::Php(php)];
    Ok(parts.into_iter().filter(is_missing).collect())
}

/// The names of the images that are there with apvm's label, of any recipe: a
/// name has its recipe's hash in it.
///
/// # Arguments
///
/// * `engine` - The engine
///
/// # Errors
///
/// [`Error::NotRunning`].
async fn there(engine: &Engine) -> Result<Vec<String>> {
    let failed = |detail| Error::NotRunning {
        engine: engine.kind(),
        detail,
    };
    tidy::named(engine, None).await.map_err(failed)
}

/// Makes the images of one PHP.
struct Making<'a> {
    /// The engine.
    engine: &'a Engine,
    /// The PHP, for the errors about any of the images.
    php: Php,
    /// The ids of the images it made. Another apvm may take their names.
    commits: Mutex<Vec<String>>,
}

impl<'a> Making<'a> {
    /// Nothing made yet.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `php` - The PHP
    const fn new(engine: &'a Engine, php: Php) -> Self {
        Self {
            engine,
            php,
            commits: Mutex::new(Vec::new()),
        }
    }

    /// The ids of the images it made so far, the first one first.
    fn commits(&self) -> Vec<String> {
        let commits = self.commits.lock();
        commits.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Makes several images, one after the other.
    ///
    /// # Arguments
    ///
    /// * `parts` - The images; the base first, if it is one of them
    ///
    /// # Errors
    ///
    /// [`Error::Image`], here and in all that follows.
    async fn all(&self, parts: &[Part]) -> Result<()> {
        for &part in parts {
            match part {
                Part::Base => self.base().await?,
                Part::Php(_) => self.php(part).await?,
            }
        }
        Ok(())
    }

    /// Makes the base.
    async fn base(&self) -> Result<()> {
        let source = Part::Base.source();
        let held = self.pulled(&source).await?;
        let made = self.base_from(held, &source).await;
        tidy::remove_untagged(self.engine, &source).await;
        made
    }

    /// Makes the base, once Alpine is there.
    ///
    /// All its containers end, also after a failure: until then their image
    /// cannot be removed.
    ///
    /// # Arguments
    ///
    /// * `held` - A container of Alpine
    /// * `source` - Alpine's name with its digest
    async fn base_from(&self, held: Held, source: &str) -> Result<()> {
        let proxies = match self.proxies_of(&held).await {
            Ok(proxies) => proxies,
            Err(error) => {
                held.finish().await;
                return Err(error);
            }
        };
        let held = if proxies.is_empty() {
            held
        } else {
            // One without them. The first one meanwhile keeps others from
            // removing Alpine
            let clean = self.start(source, false).await;
            held.finish().await;
            clean?
        };
        let made = self.fill_base(&held, &proxies).await;
        held.finish().await;
        made
    }

    /// The proxies the engine gave a container ([`recipe::PROXIES`]).
    ///
    /// # Arguments
    ///
    /// * `held` - The container
    async fn proxies_of(&self, held: &Held) -> Result<Vec<Proxy>> {
        let mut command = held.exec(&[], &["env"]);
        let tail = apvm_process::output_tail(&mut command, KEPT).await;
        let output = tail.map_err(|e| self.failed_here(&e))?.output;
        self.succeeded(&output)?;
        // Every environment has a `PATH`
        if output.stdout.is_empty() {
            return Err(self.failed(CUT_OFF));
        }
        Ok(recipe::proxies_in(&String::from_utf8_lossy(&output.stdout)))
    }

    /// Makes the base of a container of Alpine.
    ///
    /// # Arguments
    ///
    /// * `held` - The container, started without proxies
    /// * `proxies` - The proxies for its downloads. They go through the
    ///   environment of the engine's program, not through its arguments,
    ///   which other users of this machine can read
    async fn fill_base(&self, held: &Held, proxies: &[Proxy]) -> Result<()> {
        let passed: Vec<&str> = proxies.iter().map(|proxy| proxy.passed_as).collect();
        let options: Vec<&str> = passed.iter().flat_map(|name| ["--env", name]).collect();
        let script = recipe::with_proxies(BASE, proxies);
        let mut command = held.exec(&options, &["sh", "-c", &script]);
        for proxy in proxies {
            command.env(proxy.passed_as, &proxy.value);
        }
        let tail = apvm_process::output_tail(&mut command, KEPT).await;
        self.ran_to_its_end(&tail.map_err(|e| self.failed_here(&e))?.output)?;
        self.commit(held, Part::Base).await
    }

    /// Makes the image of a PHP, on the base.
    ///
    /// # Arguments
    ///
    /// * `part` - The image
    async fn php(&self, part: Part) -> Result<()> {
        let source = part.source();
        let held = self.pulled(&source).await?;
        let php = self.take_php(&held, MOST_PHP).await;
        held.finish().await;
        tidy::remove_untagged(self.engine, &source).await;
        let php = php?;

        // It needs no network, and becomes an image
        let held = self.start(&Part::Base.name(), false).await?;
        let made = self.fill_php(&held, php, part).await;
        held.finish().await;
        made
    }

    /// Takes the PHP out of a container of its official image.
    ///
    /// # Arguments
    ///
    /// * `held` - The container
    /// * `most` - The most bytes the tar may have
    ///
    /// # Returns
    ///
    /// A tar, in a file without a name: it is gone with apvm. And its size.
    ///
    /// # Errors
    ///
    /// Also when its end is missing. The last word of the script does not tell:
    /// it comes on stderr, which an engine may pass on before the end of stdout.
    async fn take_php(&self, held: &Held, most: u64) -> Result<(File, u64)> {
        let mut tar = tempfile::tempfile().map_err(|e| self.failed_here(&e))?;
        let to = tar.try_clone().map_err(|e| self.failed_here(&e))?;
        let mut command = held.exec(&[], &["sh", "-c", PHP_OUT]);
        let saved = apvm_process::save(&mut command, to, most).await;
        let saved = saved.map_err(|e| self.failed_here(&e))?;
        let output = Output {
            status: saved.status,
            stdout: Vec::new(),
            stderr: saved.stderr,
        };
        self.ran_to_its_end(&output)?;
        if recipe::size_in(&String::from_utf8_lossy(&output.stderr)) != Some(saved.size) {
            return Err(self.failed(CUT_OFF));
        }
        tar.rewind().map_err(|e| self.failed_here(&e))?;
        Ok((tar, saved.size))
    }

    /// Makes the image of a PHP of a container of the base.
    ///
    /// # Arguments
    ///
    /// * `held` - The container
    /// * `php` - What [`Self::take_php`] took. The script checks its size once
    ///   more, as its end may be lost on the way in too
    /// * `part` - The image
    async fn fill_php(&self, held: &Held, php: (File, u64), part: Part) -> Result<()> {
        let (php, size) = php;
        let size = size.to_string();
        let mut command = held.exec(&["-i"], &["sh", "-c", PHP_IN, "sh", &size]);
        let fed = apvm_process::feed(&mut command, php).await;
        self.ran_to_its_end(&fed.map_err(|e| self.failed_here(&e))?)?;
        self.commit(held, part).await
    }

    /// Makes a container an image, unless another apvm was faster: its image
    /// may already be the ground of others.
    ///
    /// # Arguments
    ///
    /// * `held` - The container
    /// * `part` - The image
    async fn commit(&self, held: &Held, part: Part) -> Result<()> {
        if there(self.engine).await?.contains(&part.name()) {
            return Ok(());
        }
        let mut command = self.engine.command();
        command.args(recipe::commit(self.engine.kind(), held.name(), part));
        let made = self.whole(command).await;
        if let Ok(id) = &made {
            let commits = self.commits.lock();
            let mut commits = commits.unwrap_or_else(PoisonError::into_inner);
            commits.push(id.clone());
        }
        // Asked in any case: Docker refuses one of two commits to the same
        // name at the same moment, and what somebody else cleans up (such as
        // `image prune`) may be the image before it got its name
        if there(self.engine).await?.contains(&part.name()) {
            return Ok(());
        }
        made?;
        Err(self.failed("the image was removed by somebody else at once"))
    }

    /// Downloads a pinned image and starts a container of it.
    ///
    /// # Arguments
    ///
    /// * `source` - Its name with its digest
    async fn pulled(&self, source: &str) -> Result<Held> {
        self.pull(source).await?;
        match self.start(source, true).await {
            Ok(held) => Ok(held),
            // Another apvm may have cleaned up in between. Once more, and
            // never more often: Docker Hub counts the downloads
            Err(_) => {
                self.pull(source).await?;
                self.start(source, true).await
            }
        }
    }

    /// Downloads a pinned image; the engine checks its digest.
    ///
    /// # Arguments
    ///
    /// * `source` - Its name with its digest
    async fn pull(&self, source: &str) -> Result<()> {
        let mut command = self.engine.command();
        command.args(["pull", "-q", source]);
        let pulled = self.whole(command).await;
        pulled.map(drop).map_err(|error| match error {
            Error::Image {
                engine,
                php,
                detail,
                ..
            } if is_limited(detail.as_str()) => Error::Image {
                engine,
                php,
                detail,
                cause: ImageCause::DownloadLimit,
            },
            other => other,
        })
    }

    /// Starts a container of an image that is there.
    ///
    /// # Arguments
    ///
    /// * `image` - The image's name
    /// * `proxies` - Whether it gets the engine's proxies ([`recipe::run`])
    async fn start(&self, image: &str, proxies: bool) -> Result<Held> {
        let args = recipe::run(self.engine.kind(), image, proxies);
        let started = Held::start(self.engine, held::IMAGE, &args, READY, START_LIMIT).await;
        started.map_err(|error| match error {
            Error::Start { detail, .. } => self.failed(detail.as_str()),
            other => other,
        })
    }

    /// Checks that a script ran to its end: what it left becomes an image, and
    /// an exit status alone does not tell ([`CUT_OFF`]).
    ///
    /// # Arguments
    ///
    /// * `output` - Its status and what it said
    fn ran_to_its_end(&self, output: &Output) -> Result<()> {
        self.succeeded(output)?;
        let said = String::from_utf8_lossy(&output.stderr);
        if said.lines().next_back().map(str::trim) == Some(DONE) {
            return Ok(());
        }
        Err(self.failed(CUT_OFF))
    }

    /// Runs a command of the engine that must succeed and is not stopped
    /// half-way ([`to_its_end`]).
    ///
    /// # Arguments
    ///
    /// * `command` - From [`Engine::command`]
    ///
    /// # Returns
    ///
    /// The last line it printed: the id of the image.
    async fn whole(&self, command: Command) -> Result<String> {
        let ended = to_its_end(command).await;
        let output = ended.map_err(|e| self.failed_here(&e))?;
        self.succeeded(&output)?;
        let printed = String::from_utf8_lossy(&output.stdout);
        let id = printed.lines().rfind(|line| !line.trim().is_empty());
        Ok(id.unwrap_or_default().trim().to_string())
    }

    /// Checks how a command ended.
    ///
    /// # Arguments
    ///
    /// * `output` - Its status and what it said
    fn succeeded(&self, output: &Output) -> Result<()> {
        if output.status.success() {
            return Ok(());
        }
        let detail = message(output);
        // The cause may stand before the part of a long message that is shown
        let said = String::from_utf8_lossy(&output.stderr);
        Err(Error::Image {
            engine: self.engine.kind(),
            php: self.php,
            cause: cause_of(&format!("{said}\n{detail}")),
            detail,
        })
    }

    /// The error with a message of the engine.
    ///
    /// # Arguments
    ///
    /// * `said` - The message
    fn failed(&self, said: &str) -> Error {
        Error::Image {
            engine: self.engine.kind(),
            php: self.php,
            detail: Shown::text(said),
            cause: cause_of(said),
        }
    }

    /// The error for something that failed on this machine and not in the
    /// engine: a full disk here is not the engine's.
    ///
    /// # Arguments
    ///
    /// * `error` - The error
    fn failed_here(&self, error: &std::io::Error) -> Error {
        Error::Image {
            engine: self.engine.kind(),
            php: self.php,
            detail: Shown::text(&format!("on this machine: {error}")),
            cause: ImageCause::Other,
        }
    }
}

/// What a failure means, from the words of the engines, `apk` and `curl`. It
/// only chooses the advice: the message is shown in any case. Docker Hub's
/// limit is no part of it, as only a download from there can hit it
/// ([`is_limited`]).
///
/// # Arguments
///
/// * `said` - The message
fn cause_of(said: &str) -> ImageCause {
    // A package's name says nothing about certificates
    let said = said.to_lowercase().replace("ca-certificates", "");
    let has = |texts: &[&str]| texts.iter().any(|text| said.contains(text));
    if has(&["no space left on device"]) {
        ImageCause::Disk
    } else if has(&["x509", "certificate"]) {
        ImageCause::Certificate
    } else if has(&NETWORK) {
        ImageCause::Network
    } else {
        ImageCause::Other
    }
}

/// Whether a download failed for Docker Hub's limit.
///
/// # Arguments
///
/// * `said` - The message
fn is_limited(said: &str) -> bool {
    let said = said.to_lowercase();
    // As a word: a digest has such digits too
    let mut words = said.split(|c: char| !c.is_alphanumeric());
    words.any(|word| word == "429")
        || ["toomanyrequests", "rate limit"]
            .iter()
            .any(|text| said.contains(text))
}

/// What is said, in lower case, when something cannot be reached: by the
/// engines, by `apk` of old and new Alpines, by `curl`.
const NETWORK: [&str; 14] = [
    "failed to do request",
    "dial tcp",
    "i/o timeout",
    "no such host",
    "could not resolve host",
    "temporary error",
    "transient error",
    "connection refused",
    "failed to connect",
    "could not connect",
    "timed out",
    "client.timeout exceeded",
    "tls handshake timeout",
    "context deadline exceeded",
];

#[cfg(all(test, unix))]
mod tests;
