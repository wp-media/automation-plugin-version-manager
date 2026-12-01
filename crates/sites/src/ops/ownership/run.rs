//! One ownership step on a site (plan §6.8): the check, then the ladder's
//! rungs ([`next_rung`]), each followed by a re-check, until clean or none
//! applies. Checks and the root rung's preconditions are reads (tried
//! again on transport failures); repairs are never retried, and one whose
//! call did not end may still be running ([`OwnEnd::InFlight`]).

use super::script::{self, ListKind};
use super::{
    Allowed, Expected, Findings, LadderFacts, OwnershipReport, Repair, Rung, admin_commands,
    next_rung, root_plan,
};
use crate::error::Code;
use crate::ops::events::SiteCommands;
use crate::ops::report::SiteError;
use crate::ops::runner::Retries;
use crate::remote::steps::{StepOutput, Steps};
use crate::remote::{PluginEntry, Statement};
use crate::session::Session;
use crate::wp::Slug;

/// What one ownership step checks and may do.
#[derive(Debug, Clone)]
pub(crate) struct OwnRequest<'a> {
    /// The plugin.
    pub(crate) slug: &'a Slug,
    /// Its folder or file.
    pub(crate) entry: PluginEntry,
    /// Whether it is a single-file plugin.
    pub(crate) single_file: bool,
    /// Owner, group and bits (`true`), or owner and group only.
    pub(crate) full: bool,
    /// What the policy allows.
    pub(crate) allowed: Allowed,
}

/// How an ownership step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OwnEnd {
    /// Nothing mismatches (after the repairs it lists).
    Clean(OwnershipReport),
    /// Still mismatched after every rung that applied.
    Unfixable(OwnershipReport),
    /// A check could not be read; nothing else ran after it.
    Unread {
        /// What was done before.
        report: OwnershipReport,
        /// Why.
        error: SiteError,
    },
    /// A repair's call did not end: it may still be running on the site.
    InFlight {
        /// What was done before.
        report: OwnershipReport,
        /// The repair, as sent.
        command: String,
        /// The transport failure.
        error: SiteError,
    },
}

/// What a rung did.
enum Repaired {
    /// Commands were sent and ended: re-check.
    Sent,
    /// Nothing was sent (the root rung's preconditions refused).
    NotRun,
    /// A call did not end: the command may still run.
    Lost(String, SiteError),
}

/// Runs ownership steps on one site.
pub(crate) struct Ownership<'a, 't> {
    /// The site's session.
    session: &'a Session<'t>,
    /// Runs and reports the scripts.
    commands: &'a SiteCommands<'a>,
    /// When reads are tried again.
    retries: Retries,
}

impl<'a, 't> Ownership<'a, 't> {
    /// Ownership steps on `session`'s site.
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    /// * `commands` - Runs and reports the scripts
    /// * `retries` - When reads are tried again
    pub(crate) fn new(
        session: &'a Session<'t>,
        commands: &'a SiteCommands<'a>,
        retries: Retries,
    ) -> Self {
        Self {
            session,
            commands,
            retries,
        }
    }

    /// Check, then repair as `request` allows, re-checking after each rung.
    ///
    /// # Arguments
    ///
    /// * `request` - The step
    pub(crate) async fn run(&self, request: &OwnRequest<'_>) -> OwnEnd {
        let probe = self.session.probe();
        let expected = Expected::of(&probe.identity.reference);
        let facts = LadderFacts::of(probe);
        let mut report = OwnershipReport {
            entry: request.entry.path().to_string(),
            expected,
            findings: Findings::default(),
            repairs: Vec::new(),
            root_refused: None,
            root_skipped: Vec::new(),
            commands: Vec::new(),
        };
        let mut ran = Vec::new();
        let mut recheck = true;
        loop {
            if recheck {
                match self.check(request, &expected).await {
                    Ok(findings) => report.findings = findings,
                    Err(error) => return OwnEnd::Unread { report, error },
                }
            }
            let Some(rung) = next_rung(&report.findings, request.allowed, &ran, facts) else {
                break;
            };
            ran.push(rung);
            recheck = match self
                .repair(rung, request, &expected, facts, &mut report)
                .await
            {
                Repaired::Sent => true,
                Repaired::NotRun => false,
                Repaired::Lost(command, error) => {
                    return OwnEnd::InFlight {
                        report,
                        command,
                        error,
                    };
                }
            };
        }
        if report.findings.is_clean() {
            return OwnEnd::Clean(report);
        }
        report.commands = admin_commands(&report.findings, &expected, &request.entry);
        OwnEnd::Unfixable(report)
    }

    /// One check: a listing per kind, in one script, as the identity.
    ///
    /// # Arguments
    ///
    /// * `request` - The step
    /// * `expected` - The expected ownership
    async fn check(
        &self,
        request: &OwnRequest<'_>,
        expected: &Expected,
    ) -> std::result::Result<Findings, SiteError> {
        let identity = self.session.identity();
        let kinds = script::list_kinds(request.full);
        let statements: Vec<Statement> = kinds
            .iter()
            .map(|&kind| script::list(identity, &request.entry, expected, kind))
            .collect();
        let label = format!("find (ownership check of '{}')", request.slug);
        let outputs = self.read(&label, statements).await?;
        // Never let a missing listing read as clean.
        if outputs.len() != kinds.len() {
            return Err(SiteError {
                code: Code::ProbeFailed,
                message: format!(
                    "'{label}' printed {} of {} listings",
                    outputs.len(),
                    kinds.len()
                ),
            });
        }
        Ok(findings(&kinds, &outputs))
    }

    /// Run `rung`, recording what was sent in `report`.
    ///
    /// # Arguments
    ///
    /// * `rung` - The rung
    /// * `request` - The step
    /// * `expected` - The expected ownership
    /// * `facts` - Root access
    /// * `report` - The step's report
    async fn repair(
        &self,
        rung: Rung,
        request: &OwnRequest<'_>,
        expected: &Expected,
        facts: LadderFacts,
        report: &mut OwnershipReport,
    ) -> Repaired {
        let identity = self.session.identity();
        let statements = match rung {
            Rung::Group => vec![script::chgrp(identity, &request.entry, expected.owner.gid)],
            Rung::Modes => script::chmods(
                identity,
                &request.entry,
                expected,
                report.findings.bits_kinds(),
            ),
            Rung::Root => match self.root_commands(request, expected, facts, report).await {
                Some(statements) => statements,
                None => return Repaired::NotRun,
            },
        };
        self.send(rung, statements, report).await
    }

    /// The root rung's `chown`s, decided right after re-reading their
    /// preconditions; `None` (the reason in `report`) when it must not run.
    ///
    /// # Arguments
    ///
    /// * `request` - The step
    /// * `expected` - The expected ownership
    /// * `facts` - Root access
    /// * `report` - The step's report
    async fn root_commands(
        &self,
        request: &OwnRequest<'_>,
        expected: &Expected,
        facts: LadderFacts,
        report: &mut OwnershipReport,
    ) -> Option<Vec<Statement>> {
        let access = facts.root?;
        let probe = self.session.probe();
        let statements = script::root_preconditions(
            access,
            self.session.identity(),
            &request.entry,
            expected.owner.uid,
        );
        let label = format!("root repair checks of '{}'", request.slug);
        let decided = match self.read(&label, statements).await {
            Ok(outputs) => root_plan(
                &outputs,
                &request.entry,
                request.single_file,
                expected.owner,
                probe.host.login.user.id,
            ),
            Err(error) => Err(format!("its checks could not be read: {}", error.message)),
        };
        match decided {
            Ok(plan) => {
                report.root_skipped = plan.skipped;
                Some(
                    plan.commands
                        .iter()
                        .map(|command| command.statement(access))
                        .collect(),
                )
            }
            Err(reason) => {
                report.root_refused = Some(reason);
                None
            }
        }
    }

    /// Send repair `statements` once (never retried) and record each.
    ///
    /// # Arguments
    ///
    /// * `rung` - Their rung
    /// * `statements` - The commands
    /// * `report` - The step's report
    async fn send(
        &self,
        rung: Rung,
        statements: Vec<Statement>,
        report: &mut OwnershipReport,
    ) -> Repaired {
        let texts: Vec<String> = statements.iter().map(Statement::render).collect();
        let label = texts.join(" ; ");
        let mut rest = statements.into_iter();
        let Some(first) = rest.next() else {
            return Repaired::NotRun;
        };
        let result = self
            .commands
            .steps(self.session, &label, Steps::new(first, rest))
            .await;
        let outputs = match result {
            Ok(Ok(outputs)) => outputs,
            // It ran to its end; the re-check tells what it did.
            Ok(Err(error)) => {
                report
                    .repairs
                    .extend(texts.into_iter().map(|command| Repair {
                        rung,
                        command,
                        exit_code: None,
                        error: Some(format!("its output could not be read: {error}")),
                    }));
                return Repaired::Sent;
            }
            Err(error) => return Repaired::Lost(label, SiteError::from(&error)),
        };
        report.repairs.extend(
            texts
                .into_iter()
                .zip(&outputs)
                .map(|(command, output)| Repair {
                    rung,
                    command,
                    exit_code: Some(output.status),
                    error: (!output.success()).then(|| script::failure(output)),
                }),
        );
        Repaired::Sent
    }

    /// Run read-only `statements` in one script, tried again on transport
    /// failures.
    ///
    /// # Arguments
    ///
    /// * `label` - What runs, for the event
    /// * `statements` - The reads (never empty)
    async fn read(
        &self,
        label: &str,
        statements: Vec<Statement>,
    ) -> std::result::Result<Vec<StepOutput>, SiteError> {
        let mut rest = statements.into_iter();
        let first = rest.next().ok_or_else(|| SiteError {
            code: Code::InternalError,
            message: "no check to run".into(),
        })?;
        let steps = Steps::new(first, rest);
        let result = self
            .commands
            .retrying(self.retries, || {
                self.commands.steps(self.session, label, steps.clone())
            })
            .await
            .map_err(|error| SiteError::from(&error))?;
        result.map_err(|error| SiteError {
            code: Code::ProbeFailed,
            message: format!("the output of '{label}' could not be read: {error}"),
        })
    }
}

/// The findings of a check whose listings ran in `kinds` order.
///
/// # Arguments
///
/// * `kinds` - The listings
/// * `outputs` - Their outputs, in the same order
pub(crate) fn findings(kinds: &[ListKind], outputs: &[StepOutput]) -> Findings {
    let mut findings = Findings::default();
    for (kind, output) in kinds.iter().zip(outputs) {
        let listing = script::listing(output);
        match kind {
            ListKind::Owner => findings.owner = listing,
            ListKind::Group => findings.group = listing,
            ListKind::Dirs => findings.dirs = Some(listing),
            ListKind::Files => findings.files = Some(listing),
            ListKind::Open => findings.open = Some(listing),
        }
    }
    findings
}
