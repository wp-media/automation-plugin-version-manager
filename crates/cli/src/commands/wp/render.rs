//! Live progress of work on sites, on stderr (plan P5.1): the
//! [`SiteReporter`] the `apvm wp` commands hand the library's runner.
//!
//! - [`Mode::Live`] (stderr is a terminal): an `indicatif` `MultiProgress`
//!   with a `[bar] 2/5 sites` line and one spinner per site being worked
//!   on (at most `-j`, so the block stays short); a finished site's line
//!   goes away, and the whole block is cleared when the run ends, before
//!   the command prints its report.
//! - [`Mode::Plain`] (stderr is a pipe or a file, or `RUST_LOG` is set):
//!   one line per site event (`shop: started`, `shop: done`), nothing
//!   redrawn.
//! - [`Mode::Off`] (`--quiet`): nothing.
//!
//! Only progress is shown: warnings and command output belong to the
//! command's report and the run log.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use apvm_sites::{SiteEvent, SiteOutcome, SiteReporter, printable};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};

/// How progress is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Redrawn bars on a terminal.
    Live,
    /// One line per event.
    Plain,
    /// Nothing.
    Off,
}

impl Mode {
    /// The mode for a command: off when quiet, live on a terminal unless
    /// `RUST_LOG` diagnostics share it (a redrawn block would garble
    /// them), plain otherwise.
    ///
    /// # Arguments
    ///
    /// * `stderr_is_tty` - Whether stderr is a terminal
    /// * `tracing` - Whether `RUST_LOG` diagnostics are on
    /// * `quiet` - Whether the command was asked to be quiet
    pub fn choose(stderr_is_tty: bool, tracing: bool, quiet: bool) -> Self {
        if quiet {
            Self::Off
        } else if stderr_is_tty && !tracing {
            Self::Live
        } else {
            Self::Plain
        }
    }
}

/// Where plain lines go.
type LineSink = Box<dyn Fn(&str) + Send + Sync>;

/// Shows the progress of work on sites, as its [`Mode`] says.
pub struct ProgressRenderer {
    /// The mode's state.
    inner: Inner,
}

/// A [`ProgressRenderer`]'s state, by mode.
enum Inner {
    /// Bars on a terminal.
    Live(Live),
    /// Lines to a sink.
    Plain(LineSink),
    /// Nothing.
    Off,
}

impl ProgressRenderer {
    /// A renderer on the real stderr, in the mode [`Mode::choose`] picks.
    ///
    /// # Arguments
    ///
    /// * `quiet` - Whether the command was asked to be quiet
    pub fn stderr(quiet: bool) -> Self {
        use std::io::IsTerminal;
        let mode = Mode::choose(
            std::io::stderr().is_terminal(),
            crate::tracing_requested(),
            quiet,
        );
        Self::new(mode, ProgressDrawTarget::stderr(), Box::new(write_stderr))
    }

    /// A renderer in `mode`.
    ///
    /// # Arguments
    ///
    /// * `mode` - How progress is shown
    /// * `target` - Where [`Mode::Live`] draws
    /// * `lines` - Where [`Mode::Plain`] writes its lines
    pub fn new(mode: Mode, target: ProgressDrawTarget, lines: LineSink) -> Self {
        let inner = match mode {
            Mode::Live => Inner::Live(Live::new(target)),
            Mode::Plain => Inner::Plain(lines),
            Mode::Off => Inner::Off,
        };
        Self { inner }
    }
}

impl SiteReporter for ProgressRenderer {
    fn report(&self, event: &SiteEvent) {
        match &self.inner {
            Inner::Live(live) => live.report(event),
            Inner::Plain(lines) => {
                if let Some((site, text)) = site_status(event) {
                    lines(&format!("{site}: {text}"));
                }
            }
            Inner::Off => {}
        }
    }
}

/// Write `line` to stderr, best effort (a closed stderr must not stop
/// the work).
///
/// # Arguments
///
/// * `line` - The line, without its end
fn write_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// What a site's line says after `event`, with the site's id; `None` for
/// events that do not change a site's status.
///
/// # Arguments
///
/// * `event` - The event
pub fn site_status(event: &SiteEvent) -> Option<(String, String)> {
    let (site, text) = match event {
        SiteEvent::SiteStarted { site } => (site, "started".to_string()),
        SiteEvent::SiteStep { site, step } => (site, step.clone()),
        SiteEvent::SiteRetrying {
            site,
            code,
            attempt,
            attempts,
            delay,
        } => (
            site,
            format!(
                "{code}; trying again in {} (attempt {attempt} of {attempts})",
                span(*delay)
            ),
        ),
        SiteEvent::SiteFinished { site, outcome } => (site, finished_text(outcome)),
        _ => return None,
    };
    Some((printable(site), printable(&text)))
}

/// How a finished site's line ends.
///
/// # Arguments
///
/// * `outcome` - How its work ended
fn finished_text(outcome: &SiteOutcome) -> String {
    match outcome {
        SiteOutcome::Done => "✓ done".to_string(),
        SiteOutcome::Failed { code, .. } => format!("✗ failed ({code})"),
        _ => "finished".to_string(),
    }
}

/// `duration` as `3 s`, or `1500 ms` when not whole seconds.
///
/// # Arguments
///
/// * `duration` - The duration
fn span(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        format!("{} s", duration.as_secs())
    } else {
        format!("{} ms", duration.as_millis())
    }
}

/// The live display: a total bar and one spinner per running site.
struct Live {
    /// The block on the terminal.
    multi: MultiProgress,
    /// What the display tracks.
    state: Mutex<LiveState>,
}

/// The mutable part of [`Live`]: one run's, replaced whole when the next
/// run starts.
#[derive(Default)]
struct LiveState {
    /// `[bar] 2/5 sites, 1 failed`, once a run started.
    total: Option<ProgressBar>,
    /// The spinner of each running site, by id.
    running: HashMap<String, ProgressBar>,
    /// Sites whose work failed.
    failed: u64,
    /// The widest site id, so messages line up.
    width: usize,
}

/// The total line's template.
const TOTAL_TEMPLATE: &str = "[{bar:24.cyan/blue}] {pos}/{len} sites{msg}";

/// A running site's template.
const SITE_TEMPLATE: &str = "{spinner:.cyan} {prefix} {msg}";

/// Spinner frames (the build spinner's).
const TICKS: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ";

impl Live {
    /// A live display drawn on `target`.
    ///
    /// # Arguments
    ///
    /// * `target` - Where it draws (stderr, or hidden in tests)
    fn new(target: ProgressDrawTarget) -> Self {
        Self {
            multi: MultiProgress::with_draw_target(target),
            state: Mutex::new(LiveState::default()),
        }
    }

    /// Update the display for `event`.
    ///
    /// # Arguments
    ///
    /// * `event` - The event
    fn report(&self, event: &SiteEvent) {
        // A panic while holding the lock cannot leave a half-built state.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            SiteEvent::RunStarted { sites } => {
                // A renderer may serve several runs: nothing of the last
                // one carries over.
                self.clear(&mut state);
                let length = u64::try_from(sites.len()).unwrap_or(u64::MAX);
                let total = ProgressBar::new(length).with_style(style(TOTAL_TEMPLATE));
                *state = LiveState {
                    total: Some(self.multi.add(total)),
                    running: HashMap::new(),
                    failed: 0,
                    width: sites.iter().map(|id| id.chars().count()).max().unwrap_or(0),
                };
            }
            SiteEvent::SiteStarted { site } => {
                let bar = self.site_bar(site, state.width);
                state.running.insert(site.clone(), bar);
            }
            SiteEvent::SiteFinished { site, outcome } => {
                if let Some(bar) = state.running.remove(site) {
                    bar.finish_and_clear();
                    self.multi.remove(&bar);
                }
                if !matches!(outcome, SiteOutcome::Done) {
                    state.failed += 1;
                }
                if let Some(total) = &state.total {
                    if state.failed > 0 {
                        total.set_message(format!(", {} failed", state.failed));
                    }
                    total.inc(1);
                }
            }
            SiteEvent::RunFinished { .. } => self.clear(&mut state),
            SiteEvent::SiteStep { site, .. } | SiteEvent::SiteRetrying { site, .. } => {
                if let (Some(bar), Some((_, text))) = (state.running.get(site), site_status(event))
                {
                    bar.set_message(text);
                }
            }
            _ => {}
        }
    }

    /// Remove every bar of the current run and clear the block.
    ///
    /// # Arguments
    ///
    /// * `state` - The display's state (locked)
    fn clear(&self, state: &mut LiveState) {
        for (_, bar) in state.running.drain() {
            bar.finish_and_clear();
            self.multi.remove(&bar);
        }
        if let Some(total) = &state.total {
            total.finish_and_clear();
            self.multi.remove(total);
        }
        // Best effort: the report follows anyway.
        let _ = self.multi.clear();
    }

    /// A running site's spinner, added to the block.
    ///
    /// # Arguments
    ///
    /// * `site` - The site id
    /// * `width` - The widest site id
    fn site_bar(&self, site: &str, width: usize) -> ProgressBar {
        let bar = self.multi.add(
            ProgressBar::new_spinner()
                .with_style(style(SITE_TEMPLATE).tick_chars(TICKS))
                .with_prefix(format!("{:<width$}", printable(site)))
                .with_message("started"),
        );
        if !bar.is_hidden() {
            bar.enable_steady_tick(Duration::from_millis(80));
        }
        bar
    }
}

/// The style of `template` (a constant of this module, checked by a test;
/// the default style if it were ever refused).
///
/// # Arguments
///
/// * `template` - An indicatif template
fn style(template: &str) -> ProgressStyle {
    ProgressStyle::with_template(template).unwrap_or_else(|_| ProgressStyle::default_bar())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use apvm_sites::Code;

    use super::*;

    /// Events of a run over `shop` and `blog` where `blog` fails after a
    /// retry.
    fn run_events() -> Vec<SiteEvent> {
        vec![
            SiteEvent::RunStarted {
                sites: vec!["shop".into(), "blog".into()],
            },
            SiteEvent::SiteStarted {
                site: "shop".into(),
            },
            SiteEvent::SiteStarted {
                site: "blog".into(),
            },
            SiteEvent::SiteStep {
                site: "shop".into(),
                step: "probing".into(),
            },
            SiteEvent::SiteRetrying {
                site: "blog".into(),
                code: Code::SshTimeout,
                attempt: 2,
                attempts: 3,
                delay: Duration::from_secs(1),
            },
            SiteEvent::SiteWarning {
                site: "shop".into(),
                message: "ignored here".into(),
            },
            SiteEvent::SiteFinished {
                site: "shop".into(),
                outcome: SiteOutcome::Done,
            },
            SiteEvent::SiteFinished {
                site: "blog".into(),
                outcome: SiteOutcome::Failed {
                    code: Code::SshTimeout,
                    message: "timed out".into(),
                },
            },
            SiteEvent::RunFinished { done: 1, failed: 1 },
        ]
    }

    /// A plain renderer and the lines it wrote.
    fn plain() -> (ProgressRenderer, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let renderer = ProgressRenderer::new(
            Mode::Plain,
            ProgressDrawTarget::hidden(),
            Box::new(move |line| sink.lock().expect("lines").push(line.to_string())),
        );
        (renderer, lines)
    }

    #[test]
    fn the_mode_follows_the_terminal_tracing_and_quiet() {
        assert_eq!(Mode::choose(true, false, false), Mode::Live);
        assert_eq!(Mode::choose(false, false, false), Mode::Plain);
        assert_eq!(Mode::choose(true, true, false), Mode::Plain);
        assert_eq!(Mode::choose(false, true, false), Mode::Plain);
        for (tty, tracing) in [(true, false), (false, false), (true, true)] {
            assert_eq!(Mode::choose(tty, tracing, true), Mode::Off);
        }
    }

    #[test]
    fn plain_mode_writes_one_line_per_site_event() {
        let (renderer, lines) = plain();
        for event in run_events() {
            renderer.report(&event);
        }
        assert_eq!(
            *lines.lock().expect("lines"),
            [
                "shop: started",
                "blog: started",
                "shop: probing",
                "blog: ssh_timeout; trying again in 1 s (attempt 2 of 3)",
                "shop: ✓ done",
                "blog: ✗ failed (ssh_timeout)",
            ]
        );
    }

    #[test]
    fn off_mode_shows_nothing() {
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&lines);
        let renderer = ProgressRenderer::new(
            Mode::Off,
            ProgressDrawTarget::hidden(),
            Box::new(move |line| sink.lock().expect("lines").push(line.to_string())),
        );
        for event in run_events() {
            renderer.report(&event);
        }
        assert!(lines.lock().expect("lines").is_empty());
    }

    #[test]
    fn statuses_escape_control_characters() {
        let event = SiteEvent::SiteStep {
            site: "shop".into(),
            step: "read \u{1b}[2J\n".into(),
        };
        assert_eq!(
            site_status(&event),
            Some(("shop".to_string(), "read \\u{1b}[2J\\u{a}".to_string()))
        );
        assert_eq!(
            site_status(&SiteEvent::RunFinished { done: 0, failed: 0 }),
            None
        );
    }

    #[test]
    fn retry_delays_read_in_seconds_or_milliseconds() {
        assert_eq!(span(Duration::from_secs(3)), "3 s");
        assert_eq!(span(Duration::from_millis(1500)), "1500 ms");
    }

    #[test]
    fn templates_are_accepted() {
        for template in [TOTAL_TEMPLATE, SITE_TEMPLATE] {
            assert!(ProgressStyle::with_template(template).is_ok(), "{template}");
        }
    }

    /// The live state of `renderer`.
    fn live(renderer: &ProgressRenderer) -> &Live {
        match &renderer.inner {
            Inner::Live(live) => live,
            _ => panic!("a live renderer"),
        }
    }

    #[test]
    fn live_mode_tracks_running_sites_and_the_total() {
        let renderer = ProgressRenderer::new(
            Mode::Live,
            ProgressDrawTarget::hidden(),
            Box::new(|_| panic!("live mode writes no plain lines")),
        );
        let events = run_events();
        for event in &events[..5] {
            renderer.report(event);
        }
        let display = live(&renderer);
        {
            let state = display.state.lock().expect("state");
            assert_eq!(state.width, 4);
            assert_eq!(state.running.len(), 2);
            assert_eq!(state.running["shop"].message(), "probing");
            assert_eq!(state.running["shop"].prefix(), "shop");
            assert_eq!(
                state.running["blog"].message(),
                "ssh_timeout; trying again in 1 s (attempt 2 of 3)"
            );
        }
        assert_eq!(total(display).length(), Some(2));
        assert_eq!(total(display).position(), 0);

        renderer.report(&events[5]); // a warning changes nothing
        renderer.report(&events[6]); // shop done
        {
            let state = display.state.lock().expect("state");
            assert!(
                !state.running.contains_key("shop"),
                "a finished site's line goes"
            );
            assert_eq!(state.failed, 0);
        }
        assert_eq!(total(display).position(), 1);
        assert_eq!(total(display).message(), "");

        renderer.report(&events[7]); // blog failed
        assert_eq!(total(display).position(), 2);
        assert_eq!(total(display).message(), ", 1 failed");

        let last = total(display);
        renderer.report(&events[8]);
        assert!(display.state.lock().expect("state").running.is_empty());
        assert!(last.is_finished());
    }

    /// The total bar of the current run.
    fn total(display: &Live) -> ProgressBar {
        display
            .state
            .lock()
            .expect("state")
            .total
            .clone()
            .expect("a run started")
    }

    #[test]
    fn live_mode_starts_each_run_afresh() {
        let renderer =
            ProgressRenderer::new(Mode::Live, ProgressDrawTarget::hidden(), Box::new(|_| {}));
        for event in run_events() {
            renderer.report(&event);
        }
        // A second run of one site, which fails.
        renderer.report(&SiteEvent::RunStarted {
            sites: vec!["x".into()],
        });
        let display = live(&renderer);
        let second = total(display);
        assert!(!second.is_finished());
        assert_eq!((second.position(), second.length()), (0, Some(1)));
        assert_eq!(second.message(), "");
        {
            let state = display.state.lock().expect("state");
            assert_eq!((state.failed, state.width), (0, 1));
            assert!(state.running.is_empty());
        }
        renderer.report(&SiteEvent::SiteStarted { site: "x".into() });
        renderer.report(&SiteEvent::SiteFinished {
            site: "x".into(),
            outcome: SiteOutcome::Failed {
                code: Code::SshTimeout,
                message: "timed out".into(),
            },
        });
        assert_eq!((second.position(), second.length()), (1, Some(1)));
        assert_eq!(second.message(), ", 1 failed");
    }

    #[test]
    fn a_run_started_while_another_runs_drops_its_bars() {
        let renderer =
            ProgressRenderer::new(Mode::Live, ProgressDrawTarget::hidden(), Box::new(|_| {}));
        let events = run_events();
        for event in &events[..3] {
            renderer.report(event);
        }
        let display = live(&renderer);
        let first = total(display);
        let shop = display.state.lock().expect("state").running["shop"].clone();
        renderer.report(&events[0]);
        assert!(first.is_finished());
        assert!(shop.is_finished());
        assert!(display.state.lock().expect("state").running.is_empty());
    }

    #[test]
    fn live_mode_pads_ids_and_ignores_unknown_sites() {
        let renderer =
            ProgressRenderer::new(Mode::Live, ProgressDrawTarget::hidden(), Box::new(|_| {}));
        renderer.report(&SiteEvent::RunStarted {
            sites: vec!["a".into(), "longer".into()],
        });
        renderer.report(&SiteEvent::SiteStarted { site: "a".into() });
        renderer.report(&SiteEvent::SiteStep {
            site: "unknown".into(),
            step: "probing".into(),
        });
        let display = live(&renderer);
        let state = display.state.lock().expect("state");
        assert_eq!(state.running["a"].prefix(), "a     ");
        assert_eq!(state.running["a"].message(), "started");
        assert_eq!(state.running.len(), 1);
    }
}
