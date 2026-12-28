//! `apvm container [status|clean]`: what apvm keeps in Docker or Podman for
//! builds in a container.
//!
//! Presentation only: what is apvm's and what may go is decided in
//! [`apvm_core::container::upkeep`]. Every text is made by a pure function;
//! the `--json` answers are [`json`]'s.

use std::fmt::Write as _;

use clap::{Args, Subcommand};

use apvm_core::container::upkeep::{Cleaned, Image, Kept, Purpose, Status, Used};
use apvm_core::container::{Error, Kind};
use apvm_core::{clean_containers, container_status};

use super::cache::human_bytes;
use super::inventory::{Console, Failure, table};
use super::json::Reply;

mod json;
mod settings;

use settings::with_advice;
pub use settings::{ContainerSettings, engine_advice, engine_named};

/// Arguments for the `container` command.
#[derive(Args, Debug)]
pub struct ContainerArgs {
    /// What to do (omit to show the status)
    #[command(subcommand)]
    pub action: Option<ContainerAction>,
}

/// Subcommands of `container`.
#[derive(Subcommand, Debug, Clone, Copy)]
pub enum ContainerAction {
    /// Show the engine apvm uses, and its images there with their sizes
    ///
    /// The engine is the one that `container-engine` in config names, else
    /// Docker or, if that cannot be used, Podman. Exits 0 also when there is
    /// none.
    Status,
    /// Remove apvm's images, and its leftover containers and volumes
    ///
    /// Also those of other versions of apvm. Nothing else is touched, and what
    /// a running apvm works with or any container uses stays: the output says
    /// why. The next build in a container makes its image again.
    Clean {
        /// Report what would be removed without deleting anything
        #[arg(long)]
        dry_run: bool,
    },
}

impl ContainerArgs {
    /// The action: the status when none was typed.
    fn action(&self) -> ContainerAction {
        self.action.unwrap_or(ContainerAction::Status)
    }

    /// The command's `--json` answer ([`json`]).
    ///
    /// # Arguments
    ///
    /// * `wanted` - The only engine to use, if the user chose one
    ///
    /// # Errors
    ///
    /// Those of [`clean`], and of [`Reply::document`].
    pub async fn reply(&self, wanted: Option<Kind>) -> Result<Reply, Failure> {
        match self.action() {
            ContainerAction::Status => json::status(&container_status(wanted).await),
            ContainerAction::Clean { dry_run } => {
                json::cleaned(&clean(wanted, dry_run).await?, dry_run)
            }
        }
    }

    /// Execute the command, its text printed on stdout.
    ///
    /// # Arguments
    ///
    /// * `wanted` - As for [`Self::reply`]
    ///
    /// # Errors
    ///
    /// Those of [`clean`].
    pub async fn execute(&self, wanted: Option<Kind>) -> Result<(), Failure> {
        let text = match self.action() {
            ContainerAction::Status => status_text(&container_status(wanted).await, wanted),
            ContainerAction::Clean { dry_run } => {
                cleaned_text(&clean(wanted, dry_run).await?, wanted, dry_run)
            }
        };
        Console::with_terminal(|console| console.print(&text));
        Ok(())
    }
}

/// Clean the engine that builds use.
///
/// # Arguments
///
/// * `wanted` - The only engine to use, if the user chose one
/// * `dry_run` - Remove nothing
///
/// # Errors
///
/// [`refused`].
async fn clean(wanted: Option<Kind>, dry_run: bool) -> Result<Cleaned, Failure> {
    clean_containers(wanted, dry_run).await.map_err(refused)
}

/// The failure of a clean-up without an engine to clean. The errors of a build
/// that has none tell how to get one, which is no help here.
///
/// # Arguments
///
/// * `error` - Why there is none
fn refused(error: Error) -> Failure {
    let message = match &error {
        Error::InsideContainer => "nothing was removed: apvm runs inside a container, where it \
             uses no engine. Run this on the machine that has one"
            .to_string(),
        Error::NoEngine { wanted: None } => "nothing was removed: neither Docker nor Podman is \
             installed (looked for 'docker' and 'podman' on PATH)"
            .to_string(),
        Error::NoEngine {
            wanted: Some(engine),
        } => format!(
            "nothing was removed: the chosen container engine {engine} is not installed \
             ('{engine}' is not on PATH; 'apvm config unset container-engine' chooses none)"
        ),
        _ => with_advice(&error),
    };
    Failure::Container {
        message,
        code: error.code(),
    }
}

/// The text of `status`.
///
/// # Arguments
///
/// * `status` - What was found
/// * `wanted` - The engine the user chose, if any
fn status_text(status: &Status, wanted: Option<Kind>) -> String {
    let used = match &status.engine {
        Ok(used) => used,
        Err(error) => return problem_text(error),
    };
    let mut text = format!("Container engine: {} (ready)\n", used.kind);
    text.push_str(&engine_lines(used, wanted));
    if status.images.is_empty() {
        text.push_str("  Images: none\n");
    } else {
        text.push_str("  Images:\n");
        text.push_str(&image_rows(&status.images));
        let _ = writeln!(text, "  Total: {}", human_bytes(size(&status.images)));
    }
    if status.leftover_containers > 0 {
        let count = status.leftover_containers;
        let _ = writeln!(text, "  Leftover containers: {count}");
    }
    if status.leftover_volumes > 0 {
        let count = status.leftover_volumes;
        let _ = writeln!(text, "  Leftover volumes: {count}");
    }
    text
}

/// The text of `status` when no engine can be used.
///
/// # Arguments
///
/// * `error` - Why
fn problem_text(error: &Error) -> String {
    let engine = match error {
        Error::InsideContainer => "not used here".to_string(),
        Error::NoEngine { .. } => "none".to_string(),
        _ => error.engine().map_or("not usable".to_string(), |engine| {
            format!("{engine} (not usable)")
        }),
    };
    let why = with_advice(error).replace('\n', "\n  ");
    format!("Container engine: {engine}\n  {why}\n")
}

/// Which engine it is, a line each: its context and address, as it may be on
/// another machine, and the other one that is left alone.
///
/// # Arguments
///
/// * `used` - The engine
/// * `wanted` - The engine the user chose, if any
fn engine_lines(used: &Used, wanted: Option<Kind>) -> String {
    let mut text = String::new();
    if let Some(context) = &used.context {
        let _ = writeln!(text, "  Context: {context}");
    }
    if let Some(address) = &used.address {
        let _ = writeln!(text, "  Address: {address}");
    }
    if let Some(other) = used.other {
        // Docker is asked first: it is the other one only if it failed, or if
        // the user chose Podman, when nobody asked it
        let silent = if other == Kind::Docker && wanted.is_none() {
            ", but cannot be used"
        } else {
            ""
        };
        let _ = writeln!(
            text,
            "  Note: {other} is installed too{silent}; apvm uses {}, and does not look into {other}",
            used.kind
        );
    }
    text
}

/// A row for each image: name, size, day it was made, and what else is to
/// know.
///
/// # Arguments
///
/// * `images` - The images
fn image_rows(images: &[Image]) -> String {
    let row = |image: &Image| {
        let day = image.created.as_deref().and_then(|time| time.get(..10));
        vec![
            short(&image.name).to_string(),
            human_bytes(image.bytes),
            day.unwrap_or("-").to_string(),
            remark(image),
        ]
    };
    table("    ", &images.iter().map(row).collect::<Vec<_>>())
}

/// A name with no more than the first 12 digits of its digest or id, as the
/// engines show them.
///
/// # Arguments
///
/// * `name` - The name
fn short(name: &str) -> &str {
    const DIGEST: &str = "sha256:";
    let end = name.find(DIGEST).map(|at| at + DIGEST.len() + 12);
    end.and_then(|end| name.get(..end)).unwrap_or(name)
}

/// What is special about an image; empty for one that only this apvm uses.
///
/// # Arguments
///
/// * `image` - The image
fn remark(image: &Image) -> String {
    let origin = match image.purpose {
        Purpose::Base | Purpose::Php(_) if image.current => "",
        Purpose::Base | Purpose::Php(_) => "of another apvm version",
        Purpose::Nameless => "left over, without a name",
        Purpose::Download => "left over, a download",
    };
    let shared = if image.shared {
        "an image of yours has it too: removing it frees nothing"
    } else {
        ""
    };
    let remarks = [origin, shared].into_iter().filter(|it| !it.is_empty());
    remarks.collect::<Vec<_>>().join("; ")
}

/// The text of `clean`.
///
/// # Arguments
///
/// * `cleaned` - What went, or would go
/// * `wanted` - The engine the user chose, if any
/// * `dry_run` - Whether nothing was removed
fn cleaned_text(cleaned: &Cleaned, wanted: Option<Kind>, dry_run: bool) -> String {
    let (verb, nothing) = if dry_run {
        ("Would remove", "Nothing would be")
    } else {
        ("Removed", "Nothing was")
    };
    let (used, images) = (&cleaned.engine, &cleaned.images);
    let is_nothing =
        images.is_empty() && cleaned.containers.is_empty() && cleaned.volumes.is_empty();
    let mut text = if is_nothing && cleaned.kept.is_empty() {
        format!("Nothing to remove: apvm has nothing in {}.\n", used.kind)
    } else if is_nothing {
        format!("{nothing} removed from {}.\n", used.kind)
    } else {
        format!(
            "{verb} {} image(s) ({}), {} leftover container(s) and {} leftover volume(s) from {}.\n",
            images.len(),
            freed_text(images),
            cleaned.containers.len(),
            cleaned.volumes.len(),
            used.kind,
        )
    };
    text.push_str(&image_rows(images));
    for (kind, names) in [
        ("container", &cleaned.containers),
        ("volume", &cleaned.volumes),
    ] {
        for name in names {
            let _ = writeln!(text, "    {kind} {name}");
        }
    }
    if dry_run {
        text.push_str("  (dry run — nothing was deleted)\n");
    }
    text.push_str(&engine_lines(used, wanted));
    text.push_str(&kept_text(&cleaned.kept));
    text
}

/// The space that images take or, if the user has some of them too, what of it
/// their removal frees.
///
/// # Arguments
///
/// * `images` - The images
fn freed_text(images: &[Image]) -> String {
    let space = human_bytes(freed(images));
    if images.iter().any(|image| image.shared) {
        format!("{space} freed")
    } else {
        space
    }
}

/// What stays of apvm's and why, one line each; empty when nothing does.
///
/// # Arguments
///
/// * `kept` - What stays
fn kept_text(kept: &[Kept]) -> String {
    if kept.is_empty() {
        return String::new();
    }
    let mut text = format!("  Left {} item(s) in place:\n", kept.len());
    for item in kept {
        let kind = if item.is_container { "container " } else { "" };
        let why = item.why.to_string().replace('\n', "\n      ");
        let _ = writeln!(text, "    - {kind}{}: {why}", short(&item.name));
    }
    text
}

/// The size of images together.
///
/// # Arguments
///
/// * `images` - The images
fn size(images: &[Image]) -> u64 {
    images.iter().map(|image| image.bytes).sum()
}

/// The space that the removal of images frees.
///
/// # Arguments
///
/// * `images` - The images
fn freed(images: &[Image]) -> u64 {
    let alone = images.iter().filter(|image| !image.shared);
    alone.map(|image| image.bytes).sum()
}

#[cfg(test)]
mod tests;
