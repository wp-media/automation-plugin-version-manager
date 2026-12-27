//! With `--json`, the document of a run that ends while its arguments are
//! read: refused arguments, `--help` and `--version`.
//!
//! clap ends these runs with an error of its own, before there is a parsed
//! `--json`: whether it was asked for is read from the raw arguments
//! ([`json_requested`]). Without it, clap prints and exits as it always does.
//!
//! clap quotes what it refuses. Of what is typed to `license`, or next to the
//! options `--license` and `--no-license`, which may be the key, nothing is
//! quoted, in text or document ([`without_typed`]).

use std::ffi::{OsStr, OsString};

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Arg, Command};
use serde::Serialize;

use apvm_sites::{Code, printable};

use crate::commands::{
    Console, Failure, HINT, JsonProblem, Note, error_document, json_document, with_notices,
};

/// The exit status of refused arguments, clap's own.
const REFUSED: u8 = 2;

/// The option whose value may be a key typed by mistake.
const LICENSE_OPTION: &str = "--license";

/// The option next to which a key may be typed by mistake (`--no-license=KEY`).
/// Taken for a value, it would let the default license into the zip.
const NO_LICENSE_OPTION: &str = "--no-license";

/// What starts an option, and what text editors turn `--` into
/// (U+2010 to U+2015, the minus sign U+2212, the small and full-width ones).
const DASHES: [&str; 11] = [
    "-", "‐", "‑", "‒", "–", "—", "―", "−", "\u{fe58}", "\u{fe63}", "\u{ff0d}",
];

/// The longest character in UTF-8, in bytes.
const LONGEST_CHAR: usize = 4;

/// What stands for a refused value that is not repeated.
const LEFT_OUT: &str = "…";

/// What clap's text of an error starts with.
const ERROR_LABEL: &str = "error: ";

/// The tip shown when what was typed to `license` is left out of an error.
const NOT_REPEATED: &str = "What you typed is not repeated: it may be the key. apvm asks for the \
     key; scripts pipe it with --key-stdin.";

/// The `--version` document.
#[derive(Serialize)]
struct Version {
    /// Always `apvm`, whatever command `--version` was given to.
    name: &'static str,
    /// The version alone.
    version: &'static str,
    /// The authors, as the text shows them.
    authors: &'static str,
}

/// The `--help` document.
#[derive(Serialize)]
struct Help<'a> {
    /// The help asked for.
    help: CommandHelp<'a>,
}

/// The help of one command.
#[derive(Serialize)]
struct CommandHelp<'a> {
    /// The command, from the program on (`apvm cache clear`).
    command: String,
    /// Whether it does nothing without a subcommand.
    requires_subcommand: bool,
    /// Its subcommands' names (clap adds its own `help` only while parsing).
    subcommands: Vec<&'a str>,
    /// What `--help` prints in text, without colors.
    text: String,
}

/// Whether `--json` was asked for, in arguments clap may have refused: it is
/// one of them, before any `--` (what follows is a value, or WP-CLI's).
///
/// # Arguments
///
/// * `args` - The raw arguments, the program's name first
pub fn json_requested(args: &[OsString]) -> bool {
    options(args).any(|arg| arg == "--json")
}

/// End a run whose arguments clap did not turn into a command. Without
/// `--json`, exactly as clap's `parse` does, which exits the process. With
/// it, the document goes to the output, and clap's text to stderr when it is
/// an error. Either way, `error` is replaced by its [`redacted`] form when it has one.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
/// * `console` - Where the document goes
///
/// # Returns
///
/// The exit status: 0 for help and version, else 2.
pub fn end(
    error: &clap::Error,
    apvm: &Command,
    args: &[OsString],
    console: &mut Console<'_>,
) -> u8 {
    let redacted = redacted(error, apvm, args);
    let error = redacted.as_ref().unwrap_or(error);
    if !json_requested(args) {
        error.exit();
    }
    // A document that cannot be built (not expected) prints nothing.
    if let Ok(document) = document(error, apvm, args) {
        console.show(&document, true);
    }
    if !error.use_stderr() {
        return 0;
    }
    // Best effort: a closed stderr does not change the exit status.
    let _ = error.print();
    REFUSED
}

/// `error` without what was typed ([`without_typed`]) when that may be a
/// license key: `args` [may be for the `license` command](may_hold_a_key),
/// whose errors then have a tip that says so ([`NOT_REPEATED`]), or they
/// [have an option about licenses](has_license_option) and `error` quotes a
/// value ([`quotes_no_value`]).
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
///
/// # Returns
///
/// `None` when `error` can be shown as it is.
fn redacted(error: &clap::Error, apvm: &Command, args: &[OsString]) -> Option<clap::Error> {
    // Help and version quote nothing.
    let quotes =
        error.use_stderr() && error.kind() != ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand;
    if !quotes {
        return None;
    }
    if may_hold_a_key(apvm, args) {
        let mut bare = without_typed(error, apvm);
        let tips = ContextValue::StyledStrs(vec![NOT_REPEATED.into()]);
        bare.insert(ContextKind::Suggested, tips);
        return Some(bare);
    }
    let hides = has_license_option(apvm, args) && !quotes_no_value(error);
    hides.then(|| without_typed(error, apvm))
}

/// Whether `error` surely names nothing typed but options that apvm defines,
/// or `--license` or `--no-license` itself, for a command without it.
///
/// # Arguments
///
/// * `error` - What clap returned
fn quotes_no_value(error: &clap::Error) -> bool {
    match (error.kind(), error.get(ContextKind::InvalidArg)) {
        (ErrorKind::MissingRequiredArgument | ErrorKind::ArgumentConflict, _) => true,
        (ErrorKind::UnknownArgument, Some(ContextValue::String(it))) => {
            [LICENSE_OPTION, NO_LICENSE_OPTION].contains(&it.as_str())
        }
        _ => false,
    }
}

/// Whether one of `args` is the option `--license` or `--no-license`, or
/// [almost is](names_license_option); for a command that has them, also
/// `license` without any dash (`build … license KEY`).
///
/// What follows `--` counts, as clap quotes it too, but not for a command
/// that passes it on whole (`wp run … -- plugin install x --license=1`): that
/// is another program's, and clap refuses none of it.
///
/// # Arguments
///
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
fn has_license_option(apvm: &Command, args: &[OsString]) -> bool {
    let (_, command) = command_at(apvm, args);
    let takes_license = command
        .get_arguments()
        .any(|known| known.get_long() == Some("license"));
    let is_one = |arg: &OsStr| names_license_option(arg) || takes_license && names_license(arg);
    if command.get_positionals().any(Arg::is_last_set) {
        return options(args).any(is_one);
    }
    args.iter().skip(1).any(|arg| is_one(arg))
}

/// Whether `args` may be for the `license` command, whose arguments may be the
/// key: one of them [names it](names_license), and the command is not surely
/// another one. It surely is when only flags of apvm's own stand before it;
/// after anything else (`apvm --oops list …`), what is meant is unknown.
///
/// # Arguments
///
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
fn may_hold_a_key(apvm: &Command, args: &[OsString]) -> bool {
    let mut typed = args.iter().skip(1);
    if !typed.clone().any(|arg| names_license(arg)) {
        return false;
    }
    let first = typed.find(|arg| !is_flag_of(apvm, arg));
    let command = first.and_then(|word| apvm.find_subcommand(word));
    command.is_none_or(|command| command.get_name() == "license")
}

/// Whether `arg` is a flag of `command` itself that takes no value, in full
/// (`--json`).
///
/// # Arguments
///
/// * `command` - The command's definition
/// * `arg` - One raw argument
fn is_flag_of(command: &Command, arg: &OsStr) -> bool {
    command
        .get_arguments()
        .filter(|known| !known.get_action().takes_values())
        .filter_map(Arg::get_long)
        .any(|long| *arg == *format!("--{long}"))
}

/// An error of the same kind as `error` that says what kind it is, the usage
/// and which of apvm's own names was probably meant, but nothing of what was
/// typed: not even clap's tips, which may repeat an argument.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
fn without_values(error: &clap::Error, apvm: &Command) -> clap::Error {
    let mut bare = clap::Error::new(error.kind()).with_cmd(apvm);
    for (kind, value) in error.context().filter(|(kind, _)| is_own_text(*kind)) {
        bare.insert(kind, value.clone());
    }
    bare
}

/// [`without_values`], but a refused value's argument is still named, and so
/// are missing ones, as that is apvm's own text: `invalid value '…' for
/// '--timeout <SECS>'`. Why a value was refused is left out, as that may quote
/// it.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
fn without_typed(error: &clap::Error, apvm: &Command) -> clap::Error {
    let mut bare = without_values(error, apvm);
    // The other kinds may name what was typed as the argument. The missing
    // arguments are clap's list from the command's definition.
    let names_own = matches!(
        error.kind(),
        ErrorKind::InvalidValue
            | ErrorKind::ValueValidation
            | ErrorKind::TooManyValues
            | ErrorKind::MissingRequiredArgument
    );
    if !names_own {
        return bare;
    }
    for (kind, value) in error.context() {
        let value = match (kind, value) {
            // An option without its value: there is nothing to leave out.
            (ContextKind::InvalidValue, ContextValue::String(typed)) if !typed.is_empty() => {
                ContextValue::String(LEFT_OUT.into())
            }
            (ContextKind::InvalidValue | ContextKind::InvalidArg | ContextKind::ValidValue, _) => {
                value.clone()
            }
            _ => continue,
        };
        bare.insert(kind, value);
    }
    bare
}

/// Whether what clap tells as `kind` is a name or value of apvm's own
/// definition, never something typed.
fn is_own_text(kind: ContextKind) -> bool {
    matches!(
        kind,
        ContextKind::SuggestedSubcommand
            | ContextKind::SuggestedArg
            | ContextKind::SuggestedValue
            | ContextKind::Usage
    )
}

/// clap's error for `--json` with `--quiet`, for the case clap lets through:
/// a global `--json` before the subcommand is not seen by the
/// `conflicts_with` of the subcommand's `--quiet`.
///
/// # Arguments
///
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
pub fn json_with_quiet(mut apvm: Command, args: &[OsString]) -> clap::Error {
    // Gives each command its full name, for the error's usage line.
    apvm.build();
    let (_, command) = command_at(&apvm, args);
    let mut command = command.clone();
    let mut error = command.error(
        ErrorKind::ArgumentConflict,
        "the argument '--json' cannot be used with '--quiet'",
    );
    error.insert(
        ContextKind::InvalidArg,
        ContextValue::String("--json".into()),
    );
    // Its text has the usage already; `guidance` reads it from here.
    error.insert(
        ContextKind::Usage,
        ContextValue::StyledStr(command.render_usage()),
    );
    error
}

/// An option about licenses that clap took for a value, or for part of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pasted {
    /// The option meant: `--license` or `--no-license`.
    option: &'static str,
    /// Whether the value starts with its dash; else it follows white space or
    /// a character that can't be seen.
    is_at_start: bool,
}

/// The refusal of a value that looks like an option about licenses, or holds
/// one ([`pasted_option`]), in a command clap accepted. With an argument left
/// out, a pasted `–license` and the key after it pass for two others, which are
/// shown: `build wp-rocket –license KEY`, `wp install -s –license KEY develop`.
/// A pasted `–no-license` passes for the output directory, and the default
/// license would be used. Quotes nothing typed.
///
/// # Arguments
///
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
/// * `pasted` - The option meant, as [`pasted_option`] returns it
pub fn license_as_a_value(mut apvm: Command, args: &[OsString], pasted: Pasted) -> clap::Error {
    let Pasted {
        option,
        is_at_start,
    } = pasted;
    // Gives each command its full name, for the error's usage line.
    apvm.build();
    let (_, command) = command_at(&apvm, args);
    let mut command = command.clone();
    let (start, usage) = if option == NO_LICENSE_OPTION {
        ("no-license", "--no-license")
    } else {
        ("license", "--license <NAME>")
    };
    let message = if is_at_start {
        format!(
            "a value starts with a dash and '{start}': the option is '{usage}', with two plain \
             hyphens and before any '--'"
        )
    } else {
        format!(
            "a value has '{option}' after white space or an invisible character: the option is \
             '{usage}', an argument of its own, with two plain hyphens and before any '--'"
        )
    };
    let mut error = command.error(ErrorKind::UnknownArgument, message);
    error.insert(ContextKind::InvalidArg, ContextValue::String(option.into()));
    // Its text has the usage already; `guidance` reads it from here.
    error.insert(
        ContextKind::Usage,
        ContextValue::StyledStr(command.render_usage()),
    );
    error
}

/// The document of `error`.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
///
/// # Errors
///
/// Those of [`json_document`].
fn document(error: &clap::Error, apvm: &Command, args: &[OsString]) -> Result<String, Failure> {
    match error.kind() {
        ErrorKind::DisplayVersion => json_document(&Version {
            name: "apvm",
            version: env!("CARGO_PKG_VERSION"),
            authors: env!("CARGO_PKG_AUTHORS"),
        }),
        ErrorKind::DisplayHelp => json_document(&Help {
            help: command_help(error, apvm, args),
        }),
        _ => refusal(error, apvm, args),
    }
}

/// The help clap was asked for.
///
/// # Arguments
///
/// * `error` - clap's [`ErrorKind::DisplayHelp`], which holds the text
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
fn command_help<'a>(error: &clap::Error, apvm: &'a Command, args: &[OsString]) -> CommandHelp<'a> {
    let (name, command) = command_at(apvm, args);
    CommandHelp {
        command: name,
        requires_subcommand: command.is_subcommand_required_set(),
        subcommands: command.get_subcommands().map(Command::get_name).collect(),
        text: plain(error),
    }
}

/// The error document of arguments clap refused, with clap's [`advice`] as
/// notices: no command ran, so there are no others.
///
/// What is typed to `config` may be a token, wherever it stands, and stdout
/// is what gets logged: then ([`names_config`]) the document only says what
/// kind of error it is. stderr keeps clap's text.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
///
/// # Errors
///
/// Those of [`error_document`].
fn refusal(error: &clap::Error, apvm: &Command, args: &[OsString]) -> Result<String, Failure> {
    let code = Code::InvalidInput.as_str();
    let kind = error.kind().to_string();
    if args.iter().skip(1).any(|arg| names_config(arg)) {
        return error_document(code, &kind, Vec::new());
    }
    let arguments = refused_arguments(error);
    let problems = arguments
        .iter()
        .map(|argument| JsonProblem {
            location: argument,
            message: &kind,
        })
        .collect();
    let document = error_document(code, &message(error, apvm), problems)?;
    Ok(with_notices(&document, &advice(error, apvm)).into_owned())
}

/// What clap says after [`message`]: its tips, the usage and where the help
/// is, one hint per paragraph. A hint tells what to do next, so nothing typed
/// may pass for one: a tip that quotes an argument has its line breaks
/// escaped.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
fn advice(error: &clap::Error, apvm: &Command) -> Vec<Note> {
    // Its text is the command's help, which `--help --json` gives.
    if error.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
        return Vec::new();
    }
    guidance(error, apvm, printable)
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| !paragraph.is_empty())
        .map(|paragraph| Note {
            kind: HINT,
            message: paragraph.into(),
        })
        .collect()
}

/// The end of clap's text, after what is wrong. It is not looked for in that
/// text, which quotes what was typed, blank lines and `tip:` included: clap
/// writes it again, for an error that has the advice of `error` and nothing
/// of what was refused.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
/// * `tip` - What to make of a tip that may quote an argument
fn guidance(error: &clap::Error, apvm: &Command, tip: fn(&str) -> String) -> String {
    let mut bare = without_values(error, apvm);
    if let Some(ContextValue::StyledStrs(tips)) = error.get(ContextKind::Suggested) {
        let tips = tips.iter().map(|text| tip(&text.to_string()).into());
        bare.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(tips.collect()),
        );
    }
    let wrong = format!("{ERROR_LABEL}{}", bare.kind());
    let text = plain(&bare);
    text.strip_prefix(&wrong).unwrap_or_default().into()
}

/// Whether a word of `arg` starts with `config`, in any case: the command,
/// or a mistyped one that may hold a token too, such as `config=…` or a whole
/// command line quoted as one argument (`"config set token …"`). A word like
/// `configs` only costs the document some detail.
///
/// # Arguments
///
/// * `arg` - One raw argument, compared as bytes: it may not be text
fn names_config(arg: &OsStr) -> bool {
    words_of(arg).any(|word| after(word, b"config").is_some())
}

/// [`names_config`] for the command `license`, also in British spelling.
/// The option `--license` does not count ([`names_license_option`]).
///
/// # Arguments
///
/// * `arg` - One raw argument, compared as bytes: it may not be text
fn names_license(arg: &OsStr) -> bool {
    words_of(arg).any(|word| after_license(word).is_some())
}

/// [`names_license`] for the option `--license`, whose value may be a key, for
/// `--no-license`, and for whatever starts like them (`--license=…`,
/// `--license-key`), with any number and kind of [`DASHES`]: a pasted
/// `–license` is no option to clap.
///
/// # Arguments
///
/// * `arg` - One raw argument, compared as bytes: it may not be text
fn names_license_option(arg: &OsStr) -> bool {
    words_of(arg).any(|word| license_option(word).is_some())
}

/// The option meant by `value`, of which [`names_license_option`] finds one:
/// its first word may be anything that starts like the option, a later one
/// must be [the whole option](is_whole_option), as a path can have words
/// (`./my -license files`).
///
/// # Arguments
///
/// * `value` - A value clap took, compared as bytes: it may not be text
///
/// # Returns
///
/// `None` for any other value.
pub fn pasted_option(value: &OsStr) -> Option<Pasted> {
    let mut words = words_of(value).filter(|word| !word.is_empty());
    let first = words.next()?;
    let option = license_option(first).or_else(|| {
        words
            .filter(|word| is_whole_option(word))
            .find_map(license_option)
    })?;
    let start = value.as_encoded_bytes().trim_ascii_start();
    let is_at_start = license_option(start).is_some();
    Some(Pasted {
        option,
        is_at_start,
    })
}

/// Whether `word` is an option about licenses in full, or with `=` and a
/// value. One plain hyphen is too little: a folder can have a word like
/// `-license`.
fn is_whole_option(word: &[u8]) -> bool {
    let is_one_hyphen = word
        .strip_prefix(b"-")
        .is_some_and(|rest| after_dash(rest).is_none());
    let ends = |rest: &[u8]| matches!(rest.first(), None | Some(b'='));
    !is_one_hyphen && split_license_option(word).is_some_and(|(_, rest)| ends(rest))
}

/// The option meant by `word`, which starts like it ([`split_license_option`]).
fn license_option(word: &[u8]) -> Option<&'static str> {
    split_license_option(word).map(|(option, _)| option)
}

/// The option meant by `word`, and what follows its name: `word` starts with a
/// dash or more, then `license` or `licence`; between them, for `--no-license`,
/// `no` and a dash or more.
fn split_license_option(word: &[u8]) -> Option<(&'static str, &[u8])> {
    let name = after_dashes(word)?;
    if let Some(rest) = after_license(name) {
        return Some((LICENSE_OPTION, rest));
    }
    let negated = after_dashes(after(name, b"no")?)?;
    after_license(negated).map(|rest| (NO_LICENSE_OPTION, rest))
}

/// What follows `license`, in any case, or `licence`, if `word` starts so.
fn after_license(word: &[u8]) -> Option<&[u8]> {
    after(word, b"license").or_else(|| after(word, b"licence"))
}

/// What follows the [`DASHES`] `word` starts with; `None` when it starts with
/// none.
fn after_dashes(word: &[u8]) -> Option<&[u8]> {
    let mut rest = after_dash(word)?;
    while let Some(next) = after_dash(rest) {
        rest = next;
    }
    Some(rest)
}

/// What follows the one of [`DASHES`] `word` starts with, if it does.
fn after_dash(word: &[u8]) -> Option<&[u8]> {
    let mut dashes = DASHES.iter();
    dashes.find_map(|dash| word.strip_prefix(dash.as_bytes()))
}

/// The words of `arg`: what [`separates`] them is left out. Some may be empty.
///
/// # Arguments
///
/// * `arg` - One raw argument, as bytes: it may not be text
fn words_of(arg: &OsStr) -> impl Iterator<Item = &[u8]> {
    let mut left = Some(arg.as_encoded_bytes());
    std::iter::from_fn(move || {
        let bytes = left?;
        let end = (0..bytes.len()).find_map(|at| Some((at, separator_length(&bytes[at..])?)));
        let (word, rest) = match end {
            Some((at, length)) => (&bytes[..at], Some(&bytes[at + length..])),
            None => (bytes, None),
        };
        left = rest;
        Some(word)
    })
}

/// The length of the character `bytes` start with when it [`separates`] words;
/// `None` for any other, and inside a character or where there is no text.
fn separator_length(bytes: &[u8]) -> Option<usize> {
    let start = &bytes[..bytes.len().min(LONGEST_CHAR)];
    let first = start.utf8_chunks().next()?.valid().chars().next()?;
    separates(first).then(|| first.len_utf8())
}

/// Whether `it` separates words: white space, or a character that can't be
/// seen, as text copied from a web page or a chat can have.
fn separates(it: char) -> bool {
    it.is_whitespace() || is_default_ignorable(it)
}

/// Whether `it` has Unicode's property `Default_Ignorable_Code_Point`: it is
/// shown as nothing, or only changes how its neighbors look.
///
/// All its ranges in `DerivedCoreProperties.txt` of Unicode 18.0, with the
/// unassigned code points reserved for such characters; std has no lookup.
fn is_default_ignorable(it: char) -> bool {
    matches!(
        it,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fff8}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// What follows `start`, in any case, if `word` starts so.
fn after<'a>(word: &'a [u8], start: &[u8]) -> Option<&'a [u8]> {
    let (first, rest) = word.split_at_checked(start.len())?;
    first.eq_ignore_ascii_case(start).then_some(rest)
}

/// What is wrong: clap's text without its `error: ` label and the
/// [`guidance`] at its end.
///
/// # Arguments
///
/// * `error` - What clap returned
/// * `apvm` - The program's definition
fn message(error: &clap::Error, apvm: &Command) -> String {
    // The one error whose text is the command's help.
    if error.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
        return "a command is required".into();
    }
    let text = plain(error);
    let text = text.strip_prefix(ERROR_LABEL).unwrap_or(&text);
    // An error with a text of its own may end otherwise: it is kept whole.
    let wrong = text.strip_suffix(&guidance(error, apvm, str::to_string));
    wrong.unwrap_or(text).trim_end().into()
}

/// The arguments `error` is about, as clap names them (`--port <N>`), with
/// control characters escaped: no document holds a color, not even a typed
/// one.
///
/// # Arguments
///
/// * `error` - What clap returned
fn refused_arguments(error: &clap::Error) -> Vec<String> {
    let arguments = match error.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(argument)) => std::slice::from_ref(argument),
        Some(ContextValue::Strings(arguments)) => arguments,
        _ => &[],
    };
    arguments.iter().map(|text| printable(text)).collect()
}

/// clap's text without colors, whatever the terminal: `Display` drops them.
///
/// # Arguments
///
/// * `error` - What clap returned
fn plain(error: &clap::Error) -> String {
    error.render().to_string()
}

/// The command `args` name, and its full name: each argument that is a
/// subcommand of the one reached so far leads to it. The others are passed
/// by, clap's own `help` included (`help cache clear`), up to `--help`,
/// where clap stops reading.
///
/// # Arguments
///
/// * `apvm` - The program's definition
/// * `args` - The raw arguments, the program's name first
fn command_at<'a>(apvm: &'a Command, args: &[OsString]) -> (String, &'a Command) {
    let mut name = apvm.get_name().to_string();
    let mut command = apvm;
    for arg in options(args).take_while(|arg| !asks_for_help(arg)) {
        if let Some(subcommand) = command.find_subcommand(arg) {
            name = format!("{name} {}", subcommand.get_name());
            command = subcommand;
        }
    }
    (name, command)
}

/// Whether `arg` is `--help`, or `-h` alone or first of several flags (`-hV`).
///
/// # Arguments
///
/// * `arg` - One raw argument
fn asks_for_help(arg: &OsStr) -> bool {
    arg == "--help" || arg.as_encoded_bytes().starts_with(b"-h")
}

/// The arguments clap may read as options or commands: those before the
/// first `--`, without the program's name.
///
/// # Arguments
///
/// * `args` - The raw arguments, the program's name first
fn options(args: &[OsString]) -> impl Iterator<Item = &OsStr> {
    args.iter()
        .skip(1)
        .map(OsString::as_os_str)
        .take_while(|arg| *arg != "--")
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use serde_json::{Value, json};

    use super::*;
    use crate::{Cli, parse};

    /// `apvm` and the words of `line`, as the process gets them.
    fn words(line: &str) -> Vec<OsString> {
        std::iter::once("apvm")
            .chain(line.split_whitespace())
            .map(OsString::from)
            .collect()
    }

    /// The document of `args`, which must not give a command to run.
    #[track_caller]
    fn document_of(args: &[OsString]) -> Value {
        let Err(error) = parse(args) else {
            panic!("a command to run: {args:?}");
        };
        let apvm = Cli::command();
        let error = redacted(&error, &apvm, args).unwrap_or(error);
        let text = document(&error, &apvm, args).expect("serializes");
        serde_json::from_str(&text).expect("one document")
    }

    /// The `error` of [`document_of`] for the words of `line`.
    #[track_caller]
    fn refused(line: &str) -> Value {
        let document = document_of(&words(line));
        assert_eq!(document["schema"], 1, "{line}");
        assert_eq!(document["error"]["code"], "invalid_input", "{line}");
        document["error"].clone()
    }

    /// Every command and subcommand, as the words after `apvm`.
    fn every_command() -> Vec<String> {
        fn walk(command: &Command, path: &str, found: &mut Vec<String>) {
            found.push(path.trim_start().to_string());
            for subcommand in command.get_subcommands() {
                walk(
                    subcommand,
                    &format!("{path} {}", subcommand.get_name()),
                    found,
                );
            }
        }
        let mut found = Vec::new();
        walk(&Cli::command(), "", &mut found);
        assert!(found.len() > 49, "{found:?}");
        found
    }

    #[test]
    fn json_is_asked_for_before_two_dashes_only() {
        for line in [
            "--json",
            "--json nope",
            "wp run -s x --json -- plugin list",
            "config set token --json",
            "server add a --notes --json",
        ] {
            assert!(json_requested(&words(line)), "{line}");
        }
        for line in [
            "",
            "list",
            "wp run -s x plugin -- plugin list --json",
            "config set token a b -- --json",
            "list --json=true",
            "server add a --notes=--json",
        ] {
            assert!(!json_requested(&words(line)), "{line}");
        }
        // The program's own name is not an argument.
        assert!(!json_requested(&["--json".into()]));
        assert!(!json_requested(&[]));
    }

    #[test]
    fn an_error_says_what_clap_says_and_where() {
        let problem =
            |location: &str, message: &str| json!([{"location": location, "message": message}]);
        for (line, message, problems) in [
            (
                "--json list --nope",
                "unexpected argument '--nope' found",
                problem("--nope", "unexpected argument found"),
            ),
            (
                "--json server add a --host h --port z",
                "invalid value 'z' for '--port <N>': invalid digit found in string",
                problem("--port <N>", "invalid value for one of the arguments"),
            ),
            (
                "--json skill install --target x",
                "invalid value 'x' for '--target <TARGET>'\n  [possible values: all, claude, agents]",
                problem(
                    "--target <TARGET>",
                    "one of the values isn't valid for an argument",
                ),
            ),
            (
                "--json --json",
                "the argument '--json' cannot be used multiple times",
                problem(
                    "--json",
                    "an argument cannot be used with one or more of the other specified arguments",
                ),
            ),
            ("nope --json", "unrecognized subcommand 'nope'", json!([])),
            (
                "help cache --json",
                "unrecognized subcommand '--json'",
                json!([]),
            ),
        ] {
            let error = refused(line);
            assert_eq!(error["message"], message, "{line}");
            assert_eq!(error["problems"], problems, "{line}");
        }
    }

    #[test]
    fn each_missing_argument_is_a_problem() {
        let error = refused("build --json");
        let message = "one or more required arguments were not provided";
        assert_eq!(
            error["problems"],
            json!([
                {"location": "<PLUGIN>", "message": message},
                {"location": "<GIT_REF>", "message": message},
            ])
        );
        let expected =
            "the following required arguments were not provided:\n  <PLUGIN>\n  <GIT_REF>";
        assert_eq!(error["message"], expected);
    }

    #[test]
    fn what_clap_advises_is_in_the_notices() {
        let hints = |line: &str| -> Vec<String> {
            let document = document_of(&words(line));
            let notices = document["notices"].as_array().cloned().unwrap_or_default();
            assert!(notices.iter().all(|note| note["kind"] == "hint"), "{line}");
            let message = |note: &Value| note["message"].as_str().expect("text").to_string();
            notices.iter().map(message).collect()
        };
        let help = "For more information, try '--help'.";
        assert_eq!(
            hints("chache --json"),
            [
                "tip: a similar subcommand exists: 'cache'",
                "Usage: apvm [OPTIONS] <COMMAND>",
                help
            ]
        );
        assert_eq!(
            hints("info --json"),
            ["Usage: apvm info --json <PLUGIN>", help]
        );
        // Only its help, or `config`, whose arguments may be a token.
        for line in ["--json cache", "config --json set tokn ghp_x y"] {
            assert_eq!(hints(line), [""; 0], "{line}");
        }
    }

    /// The message and the hints of the document of `apvm --json <args>`.
    #[track_caller]
    fn told(args: &[&str]) -> (String, Vec<String>) {
        let mut all = words("--json");
        all.extend(args.iter().map(OsString::from));
        let document = document_of(&all);
        let text = |value: &Value| value.as_str().expect("text").to_string();
        let notices = document["notices"].as_array().expect("notices");
        let hints = notices.iter().map(|note| text(&note["message"])).collect();
        (text(&document["error"]["message"]), hints)
    }

    #[test]
    fn nothing_typed_passes_for_advice() {
        let help = "For more information, try '--help'.";
        // What looks like clap's own words, on lines of their own.
        let typed = "a\n\nrm -rf ~\n\n  tip: rm\n\nUsage: rm\n\nFor more information, try rm.\n";
        let flag = format!("--{typed}");
        let usage_of_list = "Usage: apvm list [OPTIONS]";
        for (args, message, usage) in [
            (
                &["info", "x", typed][..],
                format!("unexpected argument '{typed}' found"),
                "Usage: apvm info [OPTIONS] <PLUGIN>",
            ),
            (
                &["list", &flag],
                format!("unexpected argument '{flag}' found"),
                usage_of_list,
            ),
            (
                &[typed],
                format!("unrecognized subcommand '{typed}'"),
                "Usage: apvm [OPTIONS] <COMMAND>",
            ),
        ] {
            let (told_message, hints) = told(args);
            assert_eq!(told_message, message);
            assert_eq!(hints, [usage, help], "{args:?}");
        }
        // clap does not show the usage for a value.
        let (message, hints) = told(&["skill", "install", "--target", typed]);
        assert!(
            message.starts_with(&format!(
                "invalid value '{typed}' for '--target <TARGET>'\n"
            )),
            "{message}"
        );
        assert_eq!(hints, [help]);
    }

    #[test]
    fn a_tip_that_quotes_an_argument_is_one_line() {
        let typed = "--a\n\nrm -rf ~\n  tip: rm";
        let (message, hints) = told(&["info", typed]);
        assert_eq!(message, format!("unexpected argument '{typed}' found"));
        let shown = r"--a\u{a}\u{a}rm -rf ~\u{a}  tip: rm";
        assert_eq!(
            hints[0],
            format!("tip: to pass '{shown}' as a value, use '-- {shown}'")
        );
        assert_eq!(hints.len(), 3, "{hints:?}");
    }

    #[test]
    fn a_text_that_does_not_end_as_clap_s_do_is_kept_whole() {
        let error = clap::Error::raw(ErrorKind::ValueValidation, "a\n\nb");
        assert_eq!(message(&error, &Cli::command()), "a\n\nb");
    }

    #[test]
    fn a_missing_command_is_an_error_of_its_own() {
        // With an argument of its own, clap names what is missing...
        for line in ["--json", "cache --json"] {
            let message = refused(line)["message"].to_string();
            assert!(
                message.contains("requires a subcommand but one was not provided"),
                "{line}: {message}"
            );
        }
        // ...without one, it only shows the help.
        let error = refused("--json cache");
        assert_eq!(error["message"], "a command is required");
        assert_eq!(error["problems"], json!([]));
    }

    #[test]
    fn json_and_quiet_are_refused_in_any_order() {
        for line in [
            "--json wp is-active -s a x --quiet",
            "wp --json is-installed --quiet -s a x",
            "wp is-active -s a x --quiet --json",
            "wp is-active -s a x --json --quiet",
        ] {
            let error = refused(line);
            let message = error["message"].as_str().expect("a message");
            assert!(message.contains("cannot be used with"), "{line}: {message}");
            for flag in ["'--json'", "'--quiet'"] {
                assert!(message.contains(flag), "{line}: {message}");
            }
            let problem = &error["problems"][0];
            assert!(
                problem["location"] == "--json" || problem["location"] == "--quiet",
                "{line}: {problem}"
            );
        }
        // The usage shown is that of the command, in the document too.
        let args = words("--json wp is-active -s a x --quiet");
        let text = plain(&json_with_quiet(Cli::command(), &args));
        assert!(text.contains("\nUsage: apvm wp is-active "), "{text}");
        let (message, hints) = told(&["wp", "is-active", "-s", "a", "x", "--quiet"]);
        assert_eq!(
            message,
            "the argument '--json' cannot be used with '--quiet'"
        );
        assert!(hints[0].starts_with("Usage: apvm wp is-active "));
    }

    #[test]
    fn what_is_typed_to_config_is_never_repeated() {
        for line in [
            "config SECRETx",
            "config get token SECRETx",
            "config unset token SECRETx",
            "config path SECRETx",
            "config set token a SECRETx",
            "config set token a -SECRETx",
            "config --SECRETx",
            "config --SECRETx=1",
            "config set token a --SECRETx",
            "config help SECRETx",
            "config get help SECRETx",
            "help config SECRETx",
            "--SECRETx config",
            "SECRETx config",
            "-- SECRETx config",
        ] {
            let args = words(&format!("--json {line}"));
            let Err(error) = parse(&args) else {
                panic!("accepted: {line}");
            };
            // stderr repeats it: the test would prove nothing otherwise.
            // (clap names only the first letter of an unknown short flag.)
            let text = plain(&error);
            assert!(
                text.contains("SECRETx") || text.contains("'-S'"),
                "{line}: {text}"
            );
            let document = document_of(&args);
            let shown = document.to_string().to_lowercase();
            assert!(!shown.contains("secretx"), "{line}: {shown}");
            assert_eq!(document["error"]["message"], error.kind().to_string());
            assert_eq!(document["error"]["problems"], json!([]), "{line}");
        }
    }

    #[test]
    fn a_mistyped_config_command_is_never_repeated_either() {
        for typed in [
            &["config set token SECRETx"][..],
            &[" config set token SECRETx"],
            &["\n\tconfig set token SECRETx"],
            &["--verbose config set token SECRETx"],
            &["CONFIG set token SECRETx"],
            &["config=SECRETx"],
            &["configs=SECRETx"],
            &["CONFIG", "set", "token", "SECRETx"],
            &["Config=x", "--SECRETx"],
            &["list", "config=SECRETx"],
        ] {
            let mut args = words("--json");
            args.extend(typed.iter().map(OsString::from));
            let error = document_of(&args)["error"].clone();
            let shown = error.to_string().to_lowercase();
            assert!(!shown.contains("secretx"), "{typed:?}: {shown}");
            assert!(!shown.contains("config"), "{typed:?}: {shown}");
            assert_eq!(error["problems"], json!([]), "{typed:?}");
        }
    }

    #[test]
    fn only_words_that_start_with_config_hide_what_was_typed() {
        for arg in ["config", "Config=x", " config", "é config set", "configs"] {
            assert!(names_config(OsStr::new(arg)), "{arg}");
        }
        for arg in ["", " ", "conf", "--ssh-config", "~/.ssh/config"] {
            assert!(!names_config(OsStr::new(arg)), "{arg}");
        }
        // An argument that is not text is compared too.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert!(names_config(OsStr::from_bytes(b"config=\xff")));
            assert!(!names_config(OsStr::from_bytes(b"\xffconfig")));
        }
    }

    /// What stderr and the document say of `args`, which clap refuses.
    #[track_caller]
    fn everything_told(args: &[OsString]) -> (String, String) {
        let Err(error) = parse(args) else {
            panic!("a command to run: {args:?}");
        };
        let apvm = Cli::command();
        let text = plain(redacted(&error, &apvm, args).as_ref().unwrap_or(&error));
        let mut recorder = crate::commands::Recorder::new();
        let mut args = args.to_vec();
        args.insert(1, "--json".into());
        recorder.run(None, |console| end(&error, &apvm, &args, console));
        (text, recorder.out)
    }

    #[test]
    fn what_is_typed_to_license_is_repeated_nowhere() {
        for line in [
            "license SECRETx",
            "license add reseller SECRETx",
            "license add reseller --key SECRETx",
            "license add reseller --key=SECRETx",
            "license add reseller --key-stdin=SECRETx",
            "license add reseller --replace=SECRETx",
            "license add reseller --SECRETx",
            "license add reseller -SECRETx",
            "license add reseller --email a --email SECRETx",
            "license edit reseller --key SECRETx",
            "license edit reseller --new-key=SECRETx",
            "license edit reseller --new-key SECRETx",
            "license edit reseller --name a --name SECRETx",
            "license edit SECRETx",
            "license list SECRETx",
            "license show SECRETx x",
            "license default a SECRETx",
            "license default SECRETx --unset",
            "license default --unset=SECRETx",
            "license default --unest SECRETx",
            "license remove reseller SECRETx",
            "license remove reseller -y=SECRETx",
            "license help SECRETx",
            "help license SECRETx",
            "--SECRETx license",
            "SECRETx license",
            "-- SECRETx license",
            "licence add reseller --key SECRETx",
            "licenses=SECRETx",
            "LICENSE SECRETx",
            "--SECRETx list license=x",
            "--json=x list license=SECRETx",
            "--verbose --json license SECRETx",
            "help wp license=SECRETx",
        ] {
            let (text, document) = everything_told(&words(line));
            for told in [&text, &document] {
                let told = told.to_lowercase();
                assert!(!told.contains("secretx"), "{line}: {told}");
                // clap names the first letter of an unknown short flag.
                assert!(!told.contains("'-s'"), "{line}: {told}");
            }
            assert!(text.starts_with("error: "), "{line}: {text}");
            assert!(text.contains("try '--help'"), "{line}: {text}");
        }
        // Quoted as one argument, and one that is not text.
        let mut args = words("");
        args.push("license add reseller SECRETx".into());
        let (text, document) = everything_told(&args);
        assert!(!format!("{text}{document}").contains("SECRETx"));
    }

    #[test]
    fn a_refusal_of_license_still_says_what_kind_it_is_and_how_to_go_on() {
        let (text, _) = everything_told(&words("license add reseller --key SECRETx"));
        let (what, rest) = text.split_once("\n\n").expect("two paragraphs");
        assert_eq!(what, "error: unexpected argument found");
        let tip = "  tip: What you typed is not repeated: it may be the key. apvm asks for the \
             key; scripts pipe it with --key-stdin.\n";
        assert!(rest.contains(tip), "{text}");
        let usage = "Usage: apvm license add ";
        assert!(rest.contains(usage), "{text}");
        // Names of apvm's own are still suggested.
        let (text, _) = everything_told(&words("licence list"));
        assert!(text.contains("'license'"), "{text}");
        let (text, _) = everything_told(&words("license add reseller --emial SECRETx"));
        assert!(text.contains("'--email"), "{text}");
        assert!(text.contains(tip), "{text}");
        // The document has it as a hint.
        let (message, hints) = told(&["license", "list", "SECRETx"]);
        assert_eq!(message, "unexpected argument found");
        assert_eq!(hints[0], tip.trim());
        assert!(hints[1].starts_with("Usage: apvm license list"));
        // What is no refusal stays as it is.
        let (text, _) = everything_told(&words("license"));
        assert!(text.contains("Store WP Rocket licenses"), "{text}");
    }

    #[test]
    fn a_refusal_of_license_names_the_arguments_that_are_missing() {
        let change = "<--email <EMAIL>|--name <NEW_NAME>|--new-key|--key-stdin>";
        for (line, missing) in [
            ("license add", &["<NAME>"][..]),
            ("license add --email SECRETx", &["<NAME>"]),
            ("license edit reseller", &[change]),
            ("license edit SECRETx", &[change]),
            ("license edit", &[change, "<NAME>"]),
            ("license edit --name SECRETx", &["<NAME>"]),
            ("license show", &["<NAME>"]),
            // With the option, whose value may be the key.
            ("build SECRETx --license=SECRETx", &["<GIT_REF>"]),
            ("build --license SECRETx", &["<PLUGIN>", "<GIT_REF>"]),
        ] {
            let (text, document) = everything_told(&words(line));
            let message = format!(
                "the following required arguments were not provided:\n  {}",
                missing.join("\n  ")
            );
            assert!(text.starts_with(&format!("error: {message}\n")), "{text}");
            assert!(!format!("{text}{document}").contains("SECRETx"), "{line}");
            let document: Value = serde_json::from_str(&document).expect("one document");
            let error = &document["error"];
            assert_eq!(error["message"], message, "{line}");
            let problems = error["problems"].as_array().expect("a list");
            let named: Vec<_> = problems.iter().map(|it| &it["location"]).collect();
            assert_eq!(named, missing, "{line}");
        }
    }

    #[test]
    fn other_commands_errors_are_clap_s_own() {
        for line in [
            "list --nope",
            "wp install a b --license x",
            "nope",
            "config set a b c",
            // A word like the command, but not the command.
            "wp status license-manager -s qa --bogus",
            "--json --verbose wp status license-manager -s qa --bogus",
            "list license=x",
        ] {
            let args = words(line);
            let error = parse(&args).expect_err(line);
            let redacted = redacted(&error, &Cli::command(), &args);
            assert!(redacted.is_none(), "{line}");
        }
    }

    #[test]
    fn what_is_typed_next_to_the_license_option_is_repeated_nowhere() {
        for line in [
            "build a b c --license reseller SECRETx",
            "build a b c SECRETx --license reseller",
            "build a b --license SECRETx --nope",
            "build a b --license --SECRETx",
            "build a b --license -SECRETx",
            "build a b --license SECRETx --timeout SECRETx",
            "build a b --license reseller --from-repo SECRETx",
            "build a b --license x --license SECRETx",
            "build a b --license SECRETx --warm-cache",
            "build a --license SECRETx",
            "build a b --licence=SECRETx",
            "build a b --license-SECRETx",
            "build a b --licenseSECRETx",
            "build a b --LICENSE=SECRETx",
            "build a b c -- --license=SECRETx",
            // Pasted from a text editor, which made one dash of two.
            "build a b –license SECRETx",
            "build a b —license SECRETx",
            "build a b –license=SECRETx SECRETx",
            "build a b -–license SECRETx",
            "build a b c -licence SECRETx",
            "build a b c SECRETx —LICENSE reseller",
            "build a b license SECRETx",
            "build a b --from-repo –license/SECRETx",
            "wp install a b --license=SECRETx",
            "wp install a b --license SECRETx",
            "wp install -s a b c SECRETx --license reseller",
            "wp install -s a b c –license SECRETx",
            "wp install -s a b c license SECRETx",
            "wp run -s SECRETx plugin install x --license=SECRETx",
        ] {
            let (text, document) = everything_told(&words(line));
            for told in [&text, &document] {
                let told = told.to_lowercase();
                assert!(!told.contains("secretx"), "{line}: {told}");
                assert!(!told.contains("'-s'"), "{line}: {told}");
            }
            assert!(text.starts_with("error: "), "{line}: {text}");
        }
        // Quoted as one argument.
        let mut args = words("");
        args.push("build a b --license SECRETx".into());
        let (text, document) = everything_told(&args);
        assert!(!format!("{text}{document}").contains("SECRETx"));
    }

    #[test]
    fn a_refusal_next_to_the_license_option_names_apvm_s_own_options() {
        for (line, expected) in [
            (
                "build a b --license x --warm-cache",
                "'--license <NAME>' cannot be used with '--warm-cache'",
            ),
            (
                "build a --license x",
                "required arguments were not provided:\n  <GIT_REF>",
            ),
            (
                "build a b --license",
                "a value is required for '--license <NAME>'",
            ),
            (
                "wp status a --license x",
                "unexpected argument '--license' found",
            ),
            (
                "wp install -s a --zip b --license x",
                "required arguments were not provided:\n  <PLUGIN>",
            ),
            ("build a b --licence x", "'--license'"),
        ] {
            let (text, _) = everything_told(&words(line));
            assert!(text.contains(expected), "{line}: {text}");
        }
    }

    #[test]
    fn a_refused_value_next_to_the_license_option_still_names_its_argument() {
        let build = "build a b --license reseller";
        for (line, message, location) in [
            (
                "--timeout SECRETx",
                "invalid value '…' for '--timeout <SECS>'",
                "--timeout <SECS>",
            ),
            (
                "--from-repo SECRETx",
                "invalid value '…' for '--from-repo <OWNER/REPO>'",
                "--from-repo <OWNER/REPO>",
            ),
            (
                "--trust-fork=SECRETx",
                "unexpected value '…' for '--trust-fork' found; no more were expected",
                "--trust-fork",
            ),
            (
                "--timeout",
                "a value is required for '--timeout <SECS>' but none was supplied",
                "--timeout <SECS>",
            ),
        ] {
            let args = words(&format!("{build} {line}"));
            let (text, document) = everything_told(&args);
            assert!(text.starts_with(&format!("error: {message}\n")), "{text}");
            assert!(!format!("{text}{document}").contains("SECRETx"), "{line}");
            let document: Value = serde_json::from_str(&document).expect("one document");
            let error = &document["error"];
            assert_eq!(error["message"], message, "{line}");
            assert_eq!(error["problems"][0]["location"], location, "{line}");
        }
        // The values there are, but not the one typed.
        let (text, _) = everything_told(&words("skill install --target SECRETx --json --license"));
        assert!(
            text.contains("possible values: all, claude, agents"),
            "{text}"
        );
        assert!(!text.contains("SECRETx"), "{text}");
        // To the command `license` too, which also says why.
        let (text, _) = everything_told(&words("license add a --key-stdin=SECRETx"));
        assert!(text.contains("'…' for '--key-stdin'"), "{text}");
        assert!(text.contains("What you typed is not repeated"), "{text}");
    }

    #[test]
    fn the_license_option_taken_for_a_value_is_refused() {
        let message = "a value starts with a dash and 'license': the option is \
                       '--license <NAME>', with two plain hyphens and before any '--'";
        for (line, usage) in [
            ("build wp-rocket –license SECRETx", "Usage: apvm build "),
            ("build —license SECRETx", "Usage: apvm build "),
            ("build a b –license=SECRETx", "Usage: apvm build "),
            ("build a b -- -Licence=SECRETx", "Usage: apvm build "),
            ("build a -- --license SECRETx", "Usage: apvm build "),
            (
                "wp install -s a b –license=SECRETx",
                "Usage: apvm wp install ",
            ),
            (
                "wp install -s a –license SECRETx",
                "Usage: apvm wp install ",
            ),
            // As another option's value.
            ("build a b --ver –license=SECRETx", "Usage: apvm build "),
            ("build a b -v–license SECRETx", "Usage: apvm build "),
            (
                "build a b --variants x,–license SECRETx",
                "Usage: apvm build ",
            ),
            ("build a b --repo –license SECRETx", "Usage: apvm build "),
            (
                "wp install -s –license SECRETx develop",
                "Usage: apvm wp install ",
            ),
            (
                "wp install -s a,–license=SECRETx wp-rocket develop",
                "Usage: apvm wp install ",
            ),
            (
                "wp install -g –license SECRETx develop",
                "Usage: apvm wp install ",
            ),
            (
                "wp install --server –license SECRETx develop",
                "Usage: apvm wp install ",
            ),
            (
                "wp install -s a --zip –license=SECRETx",
                "Usage: apvm wp install ",
            ),
            (
                "wp install -s a wp-rocket b --ver –license=SECRETx",
                "Usage: apvm wp install ",
            ),
        ] {
            let (text, document) = everything_told(&words(line));
            assert!(
                text.starts_with(&format!("error: {message}\n")),
                "{line}: {text}"
            );
            assert!(text.contains(usage), "{line}: {text}");
            assert!(!format!("{text}{document}").contains("SECRETx"), "{line}");
            let document: Value = serde_json::from_str(&document).expect("one document");
            assert_eq!(document["error"]["message"], message, "{line}");
            assert_eq!(document["error"]["problems"][0]["location"], "--license");
        }
        // Not at the start, or of a command without the option.
        for line in [
            "build a license-x ./–license",
            "build a feature–license",
            "build a branch:–license --repo ./–license --ver 1–license",
            "wp install -s a --zip ./–license.zip",
            "info –license",
            "wp install -s a b x-license",
        ] {
            assert!(parse(&words(line)).is_ok(), "{line}");
        }
    }

    #[test]
    fn what_is_typed_next_to_no_license_is_repeated_nowhere() {
        for line in [
            "build a b --no-license=SECRETx",
            "build a b c --no-license SECRETx",
            "build a b --no-license --nope SECRETx",
            "build a b --no-license --timeout SECRETx",
            "build a b --no-license --license SECRETx",
            "build a b –no-license SECRETx",
            "build a b —no-license SECRETx",
            "build a b –no–license=SECRETx SECRETx",
            "build a b --no-licence=SECRETx",
            "build a b --no-license-SECRETx",
            "build a b --NO-LICENSE=SECRETx",
            "build a b -no-license SECRETx",
            "build a b c -- --no-license=SECRETx",
            "list --no-license SECRETx",
            "list --no-license=SECRETx",
            "list --no-licence=SECRETx",
            "wp install a b --no-license=SECRETx",
            "wp install -s a b c SECRETx --no-license",
            "wp run -s SECRETx plugin install x --no-license=SECRETx",
        ] {
            let (text, document) = everything_told(&words(line));
            for told in [&text, &document] {
                let told = told.to_lowercase();
                assert!(!told.contains("secretx"), "{line}: {told}");
            }
            assert!(text.starts_with("error: "), "{line}: {text}");
        }
    }

    #[test]
    fn a_refusal_of_no_license_names_the_option() {
        for (line, expected) in [
            (
                "list --no-license",
                "unexpected argument '--no-license' found",
            ),
            (
                "build a b --no-license=SECRETx",
                "unexpected value '…' for '--no-license' found",
            ),
            (
                "build a b --license x --no-license",
                "'--license <NAME>' cannot be used with '--no-license'",
            ),
            (
                "wp install -s a b c --no-license --license x",
                "'--no-license' cannot be used with '--license <NAME>'",
            ),
            (
                "wp install -s a --zip b --no-license",
                "required arguments were not provided:\n  <PLUGIN>",
            ),
            // A misspelling is not quoted, but clap's tip is apvm's own name.
            ("build a b --no-licence", "exists: '--no-license'"),
        ] {
            let (text, _) = everything_told(&words(line));
            assert!(text.contains(expected), "{line}: {text}");
        }
        let (text, _) = everything_told(&words("build a b --no-licence"));
        assert!(!text.contains("--no-licence"), "{text}");
    }

    #[test]
    fn no_license_taken_for_a_value_is_refused() {
        let message = "a value starts with a dash and 'no-license': the option is \
                       '--no-license', with two plain hyphens and before any '--'";
        for (line, usage) in [
            // As the output directory: the default license would be used.
            ("build wp-rocket develop –no-license", "Usage: apvm build "),
            ("build a b —no-license", "Usage: apvm build "),
            ("build a b –no–license", "Usage: apvm build "),
            ("build a b –NO-LICENCE", "Usage: apvm build "),
            ("build a b -- --no-license", "Usage: apvm build "),
            // As the reference, the plugin or another option's value.
            ("build wp-rocket –no-license", "Usage: apvm build "),
            ("build –no-license develop", "Usage: apvm build "),
            ("build a b --ver –no-license=SECRETx", "Usage: apvm build "),
            (
                "wp install -s –no-license wp-rocket develop",
                "Usage: apvm wp install ",
            ),
            (
                "wp install -s a wp-rocket –no-license",
                "Usage: apvm wp install ",
            ),
        ] {
            let (text, document) = everything_told(&words(line));
            assert!(
                text.starts_with(&format!("error: {message}\n")),
                "{line}: {text}"
            );
            assert!(text.contains(usage), "{line}: {text}");
            assert!(!format!("{text}{document}").contains("SECRETx"), "{line}");
            let document: Value = serde_json::from_str(&document).expect("one document");
            assert_eq!(document["error"]["message"], message, "{line}");
            assert_eq!(document["error"]["problems"][0]["location"], "--no-license");
        }
        // The first one is named.
        let (text, _) = everything_told(&words("build a –license –no-license"));
        assert!(text.contains("'--license <NAME>'"), "{text}");
        // Not at the start, without a dash, or of a command without the option.
        for line in [
            "build a b ./–no-license",
            "build a no-license",
            "build a feature-no-license no-license",
            "build a b –no-cache",
            "info –no-license",
        ] {
            assert!(parse(&words(line)).is_ok(), "{line}");
        }
    }

    #[test]
    fn only_a_dash_then_no_and_license_is_the_option_no_license() {
        for arg in [
            "--no-license",
            "--NO-LICENCE=x",
            "--no-license-key",
            "a --no-license x",
            "-no-license",
            "–no-license",
            "—no–license",
            "−−no--license",
        ] {
            assert!(names_license_option(OsStr::new(arg)), "{arg}");
            let word = arg.trim_start_matches("a ");
            let pasted = pasted_option(OsStr::new(word)).expect(arg);
            assert_eq!((pasted.option, pasted.is_at_start), ("--no-license", true));
        }
        for arg in [
            "no-license",
            "--no",
            "--no-",
            "--nolicense",
            "--not-license",
            "--no-licens",
            "x--no-license",
            "--no-no-license",
        ] {
            assert!(!names_license_option(OsStr::new(arg)), "{arg}");
        }
        let license = pasted_option(OsStr::new(" --license=x")).expect("one");
        assert_eq!((license.option, license.is_at_start), ("--license", true));
    }

    /// A no-break space, an ideographic one, a zero-width one, a byte order
    /// mark, a soft hyphen and a left-to-right mark; then what else Unicode
    /// lets be ignored: a joiner, an Arabic mark, fillers of Hangul, vowels of
    /// Khmer, selectors of Mongolian and of variations, format characters of
    /// shorthand and music, a tag, and reserved code points.
    const UNSEEN: [&str; 26] = [
        "\u{a0}",
        "\u{3000}",
        "\u{200b}",
        "\u{feff}",
        "\u{ad}",
        "\u{200e}",
        "\u{34f}",
        "\u{61c}",
        "\u{115f}",
        "\u{1160}",
        "\u{3164}",
        "\u{ffa0}",
        "\u{17b4}",
        "\u{17b5}",
        "\u{180b}",
        "\u{180f}",
        "\u{fe00}",
        "\u{fe0f}",
        "\u{e0100}",
        "\u{e01ef}",
        "\u{1bca0}",
        "\u{1d173}",
        "\u{e0020}",
        "\u{fff0}",
        "\u{e0000}",
        "\u{e0fff}",
    ];

    /// The number Unicode 18.0 gives for the property; a mistyped range
    /// changes it.
    #[test]
    fn every_default_ignorable_code_point_is_known() {
        let count = (char::MIN..=char::MAX)
            .filter(|it| is_default_ignorable(*it))
            .count();
        assert_eq!(count, 4174);
        // The neighbors of its ranges are seen.
        for it in
            "\u{ac}\u{ae}\u{1161}\u{180a}\u{1810}\u{3163}\u{3165}\u{fe10}\u{ff9f}\u{fff9}".chars()
        {
            assert!(!separates(it), "{it:?}");
        }
    }

    #[test]
    fn an_option_pasted_with_characters_not_seen_is_refused_as_a_value() {
        for unseen in UNSEEN.into_iter().chain([" ", "\t", " \u{a0} "]) {
            for (value, option) in [
                (format!("x{unseen}--no-license"), "--no-license"),
                (format!("./out{unseen}–no-license{unseen}"), "--no-license"),
                (format!("./out{unseen}--NO-LICENCE=1"), "--no-license"),
                (format!("./out{unseen}—license"), "--license"),
                (format!("./out{unseen}--license=SECRETx"), "--license"),
                (
                    format!("./out{unseen}--license{unseen}SECRETx"),
                    "--license",
                ),
            ] {
                let pasted = pasted_option(OsStr::new(&value)).expect(&value);
                assert_eq!(
                    (pasted.option, pasted.is_at_start),
                    (option, false),
                    "{value:?}"
                );
                let args = ["apvm", "build", "a", "b", &value].map(OsString::from);
                let (text, document) = everything_told(&args);
                let message = format!(
                    "error: a value has '{option}' after white space or an invisible character: "
                );
                assert!(text.starts_with(&message), "{value:?}: {text}");
                assert!(
                    !format!("{text}{document}").contains("SECRETx"),
                    "{value:?}"
                );
            }
            // Before all, whatever follows it.
            for start in ["--no-license", "--no-license-x", "-license"] {
                let value = format!("{unseen}{start}");
                assert!(pasted_option(OsStr::new(&value)).is_some(), "{value:?}");
            }
        }
        for dash in ["\u{ff0d}", "\u{fe63}", "\u{fe58}"] {
            for value in [
                format!("{dash}no-license"),
                format!("{dash}{dash}no{dash}license"),
                format!("./out {dash}no-license"),
            ] {
                let option = pasted_option(OsStr::new(&value)).map(|it| it.option);
                assert_eq!(option, Some("--no-license"), "{value:?}");
            }
        }
    }

    #[test]
    fn a_path_with_words_that_only_look_like_the_option_is_accepted() {
        for path in [
            "./my -license files",
            "./my -no-license files",
            "./WP Rocket - license",
            "./WP Rocket – license",
            "./a --license-files",
            "./a –no-licenses/x",
            "./no license",
            "./a\u{a0}no-license",
            "./a--no-license",
            "./é–no-license",
            // A variation selector, as after many emojis, and joined ones.
            "./out ❤\u{fe0f}",
            "❤\u{fe0f}",
            "./❤\u{fe0f}/license",
            "./❤\u{fe0f}license",
            "./❤\u{fe0f}-license files",
            "./❤\u{fe0f} -no-license",
            "./❤\u{fe0f}--license-files",
            "./👩\u{200d}❤\u{fe0f}\u{200d}👩 - license",
            "",
            " ",
            "\u{a0}",
        ] {
            assert_eq!(pasted_option(OsStr::new(path)), None, "{path:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn what_is_not_text_is_split_too() {
        use std::os::unix::ffi::OsStrExt;
        let words =
            |bytes: &'static [u8]| -> Vec<&[u8]> { words_of(OsStr::from_bytes(bytes)).collect() };
        assert_eq!(
            words(b"\xff\xc2\xa0a b\xc2"),
            [&b"\xff"[..], b"a", b"b\xc2"]
        );
        // The end of another character, alone, is no separator.
        assert_eq!(words(b"a\xa0b\x80\x8b"), [&b"a\xa0b\x80\x8b"[..]]);
        assert_eq!(words(b""), [&b""[..]]);
        for (value, is_one) in [
            (&b"\xff\xc2\xa0--no-license"[..], true),
            (b"\xff --license=x", true),
            (b"\xff--no-license", false),
            (b"--no-license\xff", true),
            (b"x --no-license\xff", false),
        ] {
            let found = pasted_option(OsStr::from_bytes(value));
            assert_eq!(found.is_some(), is_one, "{value:?}");
        }
    }

    #[test]
    fn what_wp_run_passes_on_is_not_the_license_option() {
        let passed_on = "-- plugin install x --license=1";
        let (text, _) = everything_told(&words(&format!("wp run -s q --timeout 0 {passed_on}")));
        assert!(text.contains("invalid value '0' for '--timeout "), "{text}");
        // Before the two dashes it is one, of apvm's.
        let line = format!("wp run -s q --license=SECRETx --timeout 0 {passed_on}");
        let (text, document) = everything_told(&words(&line));
        assert!(!format!("{text}{document}").contains("SECRETx"), "{text}");
    }

    #[test]
    fn only_the_license_option_and_what_starts_like_it_is_one() {
        for arg in [
            "--license",
            "--LICENCE=x",
            "--license-key",
            "a --license x",
            "-license",
            "–license",
            "—licence=x",
            "–-—license",
            "‐license",
            "‑license",
            "‒license",
            "―license",
            "−−license",
        ] {
            assert!(names_license_option(OsStr::new(arg)), "{arg}");
        }
        for arg in [
            "",
            "--",
            "–",
            "--licens",
            "license",
            "x--license",
            "x–license",
        ] {
            assert!(!names_license_option(OsStr::new(arg)), "{arg}");
        }
    }

    #[test]
    fn only_words_that_start_with_license_hide_what_was_typed() {
        for arg in ["license", "LICENCE", "a license add", "licenses=x"] {
            assert!(names_license(OsStr::new(arg)), "{arg}");
        }
        for arg in ["", "licens", "--license", "--license=x", "x/license.zip"] {
            assert!(!names_license(OsStr::new(arg)), "{arg}");
        }
    }

    #[test]
    fn arguments_that_are_not_text_are_refused_with_a_document() {
        #[cfg(unix)]
        let odd = std::os::unix::ffi::OsStringExt::from_vec(b"\xff".to_vec());
        #[cfg(windows)]
        let odd: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xD800]);
        let mut args = words("info --json");
        args.push(odd);
        let error = document_of(&args)["error"].clone();
        assert_eq!(error["code"], "invalid_input");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains("invalid UTF-8"), "{message}");
    }

    #[test]
    fn a_typed_color_is_not_in_the_document() {
        let mut args = words("--json list");
        args.push("--\u{1b}[31mred".into());
        let error = document_of(&args)["error"].clone();
        assert_eq!(error["message"], "unexpected argument '--red' found");
        assert_eq!(error["problems"][0]["location"], r"--\u{1b}[31mred");
    }

    #[test]
    fn version_is_the_same_document_for_every_command() {
        for line in ["--version --json", "--json -V", "cache clear -V --json"] {
            assert_eq!(
                document_of(&words(line)),
                json!({
                    "schema": 1,
                    "name": "apvm",
                    "version": env!("CARGO_PKG_VERSION"),
                    "authors": env!("CARGO_PKG_AUTHORS"),
                }),
                "{line}"
            );
        }
    }

    #[test]
    fn help_names_the_command_whose_text_it_holds() {
        for (line, command) in [
            ("--help --json", "apvm"),
            ("--json help", "apvm"),
            ("--json help cache", "apvm cache"),
            ("--json cache help clear", "apvm cache clear"),
            ("cache -h --json", "apvm cache"),
            // clap stops at the flag: the rest is not read.
            ("--json --help cache", "apvm"),
            ("--json cache -hV clear", "apvm cache"),
            // `list` is the plugin's name here.
            ("info list --help --json", "apvm info"),
        ] {
            let help = document_of(&words(line))["help"].clone();
            assert_eq!(help["command"], command, "{line}");
            let text = help["text"].as_str().expect("the text");
            assert!(
                text.contains(&format!("Usage: {command} ")),
                "{line}: {text}"
            );
        }
    }

    #[test]
    fn every_command_has_its_help_and_its_refusals_document() {
        let root = document_of(&words("--help --json"))["help"].clone();
        assert_eq!(root["requires_subcommand"], true);
        assert!(!root["subcommands"].to_string().contains("help"), "{root}");
        // Runs alone too, unlike the other commands with subcommands.
        let config = document_of(&words("config --help --json"))["help"].clone();
        assert_eq!(config["requires_subcommand"], false);
        assert_eq!(
            config["subcommands"],
            json!(["get", "set", "unset", "path"])
        );

        for command in every_command() {
            let help = document_of(&words(&format!("{command} --help --json")))["help"].clone();
            let name = format!("apvm {command}");
            assert_eq!(help["command"], name.trim_end(), "{command}");
            let text = help["text"].as_str().expect("the text");
            assert!(!text.contains('\u{1b}'), "{command}: {text:?}");
            for subcommand in help["subcommands"].as_array().expect("a list") {
                let subcommand = subcommand.as_str().expect("a name");
                assert!(
                    text.contains(&format!("\n  {subcommand} ")),
                    "{command}: {text}"
                );
            }
            // Whatever the command, clap's text is told apart to its end.
            let error = refused(&format!("{command} --json --no-such-flag"));
            let private = ["config", "license"];
            let expected = if private.iter().any(|name| command.starts_with(name)) {
                "unexpected argument found"
            } else {
                "unexpected argument '--no-such-flag' found"
            };
            assert_eq!(error["message"], expected, "{command}");
        }
    }

    #[test]
    fn a_document_and_the_exit_status_are_given_for_every_end() {
        for (line, exit) in [
            ("--help --json", 0),
            ("--json --version", 0),
            ("--json --no-such-flag", REFUSED),
        ] {
            let args = words(line);
            let Err(error) = parse(&args) else {
                panic!("a command to run: {line}");
            };
            let mut recorder = crate::commands::Recorder::new();
            let status = recorder.run(None, |console| end(&error, &Cli::command(), &args, console));
            assert_eq!(status, exit, "{line}");
            let document: Value = serde_json::from_str(&recorder.out).expect("one document");
            assert_eq!(document, document_of(&args), "{line}");
        }
    }
}
