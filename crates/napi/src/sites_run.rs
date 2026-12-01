//! `SiteManager.runWp()` / `SiteManager.classifyWp()` (plan §6.12, §11,
//! P9.3): their JS arguments, the classification's JS form and the
//! confirmation rule. The report is [`crate::sites_run_report`].
//!
//! The arguments are WP-CLI's, taken verbatim: a plain array of strings
//! (read strictly, as [`crate::sites_input`] reads lists). A lone UTF-16
//! surrogate is refused instead of becoming U+FFFD, which would change
//! the command. Which arguments and commands are refused, and which are
//! read-only, is the library's [`classify`]: Node and the CLI's
//! `apvm wp run` cannot drift apart.

use std::time::Duration;

use apvm_sites::ops::lock::MAX_LOCK_WAIT_SECS;
use apvm_sites::ops::run::{MAX_RUN_TIMEOUT_SECS, WpRun};
use apvm_sites::wp::{WpClassification, classify};
use napi::ValueType;
use napi::bindgen_prelude::{JsObjectValue, JsValue, KeyFilter, Unknown};
use napi_derive::napi;

use crate::cache_input::{own_string_keys, wrong_type};
use crate::sites_input::{Fields, check_array_keys, js_number, present, whole_number};

/// Keys of `runWp()`'s options (`JsRunWpOptions`).
const RUN_KEYS: &[&str] = &["allowWrites", "timeoutSecs", "lockWaitSecs"];

/// The `err.code` of a may-write command run without `allowWrites`.
pub const CONFIRMATION_REQUIRED: &str = "ConfirmationRequired";

/// The call's name in `runWp()`'s messages.
pub const RUN_WP: &str = "runWp()";

/// The call's name in `classifyWp()`'s messages.
pub const CLASSIFY_WP: &str = "classifyWp()";

/// `runWp()`'s options.
///
/// # TypeScript
///
/// ```typescript
/// await manager.runWp({ sites: ['shop'] }, ['plugin', 'install', 'akismet'], {
///   allowWrites: true,
///   timeoutSecs: 300,
/// });
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `read_run_options`"
)]
pub struct JsRunWpOptions {
    /// Run a `may-write` command (Node's confirmation). Without it such a
    /// command rejects with `ConfirmationRequired` before any site is
    /// reached. Default `false`.
    pub allow_writes: Option<bool>,
    /// The command's timeout, 1–1500 s. Default: each site's
    /// `commandTimeoutSecs`, clamped to 1500 with a `timeout_clamped`
    /// warning (the call must end before the site lock may go stale).
    pub timeout_secs: Option<u32>,
    /// How long to wait for a busy site lock before the site fails with
    /// `site_locked`, 0–86400 s (0: one try). Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// `runWp()`'s options, read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// Whether a may-write command may run.
    pub allow_writes: bool,
    /// The command's own timeout, seconds (1–1500).
    pub timeout_secs: Option<u32>,
    /// The wait for a busy lock, when not the manager's default.
    pub lock_wait: Option<Duration>,
}

/// Why `classifyWp()` refuses a command.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsWpRefusal {
    /// Why, for people (`argument 0 '--exec=…' …`).
    pub message: String,
    /// The refused argument's index, when one argument is refused.
    pub index: Option<u32>,
}

/// What a WP-CLI command may do (plan §6.12), as `apvm wp run` sees it.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsWpClassification {
    /// `read-only` (runs as is), `may-write` (needs `allowWrites`) or
    /// `refused` (never runs).
    #[napi(ts_type = "'read-only' | 'may-write' | 'refused'")]
    pub classification: String,
    /// Whether `runWp()` needs `allowWrites: true` for it.
    pub needs_confirmation: bool,
    /// Why it is refused; `null` unless `classification` is `refused`.
    pub refusal: Option<JsWpRefusal>,
}

impl From<&WpClassification> for JsWpClassification {
    /// The JS form of the library's classification.
    fn from(classification: &WpClassification) -> Self {
        let refusal = match classification {
            WpClassification::Refused(refusal) => Some(JsWpRefusal {
                message: refusal.to_string(),
                index: refusal
                    .index()
                    .map(|index| u32::try_from(index).unwrap_or(u32::MAX)),
            }),
            _ => None,
        };
        Self {
            classification: classification.as_str().to_string(),
            needs_confirmation: classification.needs_confirmation(),
            refusal,
        }
    }
}

/// Classify WP-CLI arguments ([`classify`]).
///
/// # Arguments
///
/// * `args` - The arguments, verbatim
pub fn classification(args: &[String]) -> JsWpClassification {
    JsWpClassification::from(&classify(args))
}

/// Read WP-CLI's arguments: a plain array of well-formed strings.
///
/// # Arguments
///
/// * `value` - The argument
/// * `what` - The call, for messages
///
/// # Errors
///
/// A message when it is missing, not an array (or one with extra
/// properties), or an item is not a string or holds a lone surrogate.
/// (An empty array is the library's refusal.)
pub fn read_args(value: Option<Unknown<'_>>, what: &str) -> Result<Vec<String>, String> {
    let value = present(value)?.ok_or_else(|| format!("{what}: `args` is required"))?;
    let kind = value.get_type().map_err(|e| e.to_string())?;
    let is_array = kind == ValueType::Object && value.is_array().map_err(|e| e.to_string())?;
    if !is_array {
        return Err(wrong_type(what, "args", args_expected(kind), kind));
    }
    let array = value.coerce_to_object().map_err(|e| e.to_string())?;
    let length = array.get_array_length().map_err(|e| e.to_string())?;
    let keys = own_string_keys(&array, KeyFilter::AllProperties).map_err(|e| e.to_string())?;
    check_array_keys(&keys, length, what, "args")?;
    (0..length)
        .map(|index| {
            let item: Unknown<'_> = array.get_element(index).map_err(|e| e.to_string())?;
            read_arg(item, what, index)
        })
        .collect()
}

/// What `args` must be, for a value of type `kind` that is no plain array.
/// `Array.isArray` holds for a `Proxy` of an array while napi's check does
/// not, so an object is told which objects are refused; a primitive is not.
///
/// # Arguments
///
/// * `kind` - The given value's type
fn args_expected(kind: ValueType) -> &'static str {
    if kind == ValueType::Object {
        "a plain array of strings (not a Proxy or an array-like object)"
    } else {
        "a plain array of strings"
    }
}

/// One of WP-CLI's arguments, exactly as given.
///
/// # Arguments
///
/// * `item` - The array item
/// * `what` - The call, for messages
/// * `index` - Its index
///
/// # Errors
///
/// A message when it is not a string or holds a lone surrogate.
fn read_arg(item: Unknown<'_>, what: &str, index: u32) -> Result<String, String> {
    let label = format!("args[{index}]");
    let kind = item.get_type().map_err(|e| e.to_string())?;
    if kind != ValueType::String {
        return Err(wrong_type(what, &label, "a string", kind));
    }
    let utf16 = item
        .coerce_to_string()
        .and_then(|text| text.into_utf16())
        .map_err(|e| e.to_string())?;
    // `as_str` is strict UTF-16 (no U+FFFD substitution).
    utf16.as_str().map_err(|_| {
        format!("{what}: `{label}` holds a lone UTF-16 surrogate, which cannot be passed verbatim")
    })
}

/// Read `runWp()`'s options.
///
/// # Arguments
///
/// * `value` - The argument (absent, `undefined`, `null`: the defaults)
///
/// # Errors
///
/// A message for a non-record, an unknown key, a wrong type, or a number
/// outside its range.
pub fn read_run_options(value: Option<Unknown<'_>>) -> Result<RunOptions, String> {
    let Some(value) = present(value)? else {
        return Ok(RunOptions::default());
    };
    let fields = Fields::read(value, RUN_WP, "options.", RUN_KEYS)?;
    Ok(RunOptions {
        allow_writes: fields.bool("allowWrites")?.unwrap_or(false),
        timeout_secs: fields
            .number("timeoutSecs")?
            .map(|secs| seconds(secs, 1, MAX_RUN_TIMEOUT_SECS, "timeoutSecs"))
            .transpose()?,
        lock_wait: fields
            .number("lockWaitSecs")?
            .map(|secs| seconds(secs, 0, MAX_LOCK_WAIT_SECS, "lockWaitSecs"))
            .transpose()?
            .map(|secs| Duration::from_secs(secs.into())),
    })
}

/// `value` as whole seconds from `min` to `max`.
///
/// # Arguments
///
/// * `value` - The option's number (any JS number)
/// * `min`, `max` - The range
/// * `key` - The option, for messages
///
/// # Errors
///
/// One message for anything else (fractional, out of range, `NaN`,
/// infinite).
fn seconds(value: f64, min: u32, max: u32, key: &str) -> Result<u32, String> {
    whole_number(value, max)
        .filter(|secs| *secs >= min)
        .ok_or_else(|| {
            format!(
                "{RUN_WP}: `options.{key}` must be a whole number of seconds from {min} to {max}, \
                 got {}",
                js_number(value)
            )
        })
}

/// The library's request for `args` with `options`.
///
/// # Arguments
///
/// * `args` - WP-CLI's arguments
/// * `options` - `runWp()`'s options
///
/// # Errors
///
/// The library's refusal (`invalid_input`): refused arguments or command,
/// or a timeout outside its range.
pub fn request(args: &[String], options: &RunOptions) -> apvm_sites::Result<WpRun> {
    let run = WpRun::new(args)?.allow_writes(options.allow_writes);
    match options.timeout_secs {
        Some(secs) => run.with_timeout(secs),
        None => Ok(run),
    }
}

/// Why `run` may not run yet: a may-write command without `allowWrites`.
///
/// # Arguments
///
/// * `run` - The request
/// * `allow_writes` - Whether writes are allowed
pub fn unconfirmed(run: &WpRun, allow_writes: bool) -> Option<String> {
    if !run.classification().needs_confirmation() || allow_writes {
        return None;
    }
    // `label` escapes control and invisible characters: one line.
    Some(format!(
        "{RUN_WP}: `{}` may write to the site; pass `allowWrites: true` to run it",
        run.label()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `args` as owned strings.
    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn classifications_mirror_the_library() {
        let read = classification(&owned(&["option", "get", "siteurl"]));
        assert_eq!(
            read,
            JsWpClassification {
                classification: "read-only".into(),
                needs_confirmation: false,
                refusal: None,
            }
        );
        let write = classification(&owned(&["eval", "echo 1;"]));
        assert_eq!(write.classification, "may-write");
        assert!(write.needs_confirmation && write.refusal.is_none());
        let exec = classification(&owned(&["option", "get", "--exec=phpinfo();"]));
        assert_eq!(exec.classification, "refused");
        assert!(!exec.needs_confirmation);
        let refusal = exec.refusal.expect("refused");
        assert_eq!(refusal.index, Some(2));
        assert!(
            refusal.message.starts_with("argument 2 "),
            "{}",
            refusal.message
        );
        let shell = classification(&owned(&["shell"])).refusal.expect("refused");
        assert_eq!(shell.index, None);
        assert_eq!(
            shell.message,
            "'wp shell' is interactive: apvm runs WP-CLI without a terminal"
        );
        let empty = classification(&[]).refusal.expect("refused");
        assert_eq!(
            (empty.message.as_str(), empty.index),
            ("no WP-CLI command was given", None)
        );
    }

    #[test]
    fn requests_carry_writes_and_a_timeout_the_library_accepts() {
        let options = RunOptions {
            allow_writes: true,
            timeout_secs: Some(1500),
            lock_wait: None,
        };
        let run = request(&owned(&["eval", "1;"]), &options).unwrap();
        assert_eq!(run.timeout(), Some(Duration::from_secs(1500)));
        assert!(run.check_allowed().is_ok());
        let default = request(&owned(&["option", "get", "x"]), &RunOptions::default()).unwrap();
        assert_eq!(default.timeout(), None);
        let too_long = RunOptions {
            timeout_secs: Some(1501),
            ..RunOptions::default()
        };
        let error = request(&owned(&["option", "get", "x"]), &too_long).unwrap_err();
        assert_eq!(error.code(), apvm_sites::Code::InvalidInput);
        let refused = request(&owned(&["--require=x.php", "option"]), &options).unwrap_err();
        assert_eq!(refused.code(), apvm_sites::Code::InvalidInput);
        assert!(refused.to_string().contains("args[0]"), "{refused}");
    }

    #[test]
    fn may_write_commands_need_allow_writes_read_only_ones_never() {
        let write = request(&owned(&["plugin", "delete", "x"]), &RunOptions::default()).unwrap();
        assert_eq!(
            unconfirmed(&write, false).as_deref(),
            Some(
                "runWp(): `wp plugin delete x` may write to the site; pass `allowWrites: true` \
                 to run it"
            )
        );
        assert_eq!(unconfirmed(&write, true), None);
        let read = request(&owned(&["plugin", "list"]), &RunOptions::default()).unwrap();
        assert_eq!(unconfirmed(&read, false), None);
        // A label with a newline stays one line.
        let eval = request(&owned(&["eval", "a\nb"]), &RunOptions::default()).unwrap();
        let message = unconfirmed(&eval, false).unwrap();
        assert!(!message.contains('\n'), "{message}");
    }

    #[test]
    fn args_name_refused_objects_only_for_an_object() {
        assert_eq!(
            wrong_type(
                "w()",
                "args",
                args_expected(ValueType::Object),
                ValueType::Object
            ),
            "w(): `args` must be a plain array of strings (not a Proxy or an array-like \
             object), got an object"
        );
        for kind in [
            ValueType::String,
            ValueType::Number,
            ValueType::Boolean,
            ValueType::Null,
            ValueType::Symbol,
            ValueType::Function,
        ] {
            assert_eq!(args_expected(kind), "a plain array of strings", "{kind:?}");
        }
    }

    #[test]
    fn seconds_are_whole_and_within_their_range() {
        assert_eq!(seconds(1.0, 1, 1500, "t"), Ok(1));
        assert_eq!(seconds(1500.0, 1, 1500, "t"), Ok(1500));
        assert_eq!(seconds(0.0, 0, 86_400, "w"), Ok(0));
        assert_eq!(seconds(-0.0, 0, 86_400, "w"), Ok(0));
        for (value, shown) in [
            (0.0, "0"),
            (1501.0, "1501"),
            (1.5, "1.5"),
            (-1.0, "-1"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
        ] {
            assert_eq!(
                seconds(value, 1, 1500, "timeoutSecs"),
                Err(format!(
                    "runWp(): `options.timeoutSecs` must be a whole number of seconds from 1 to \
                     1500, got {shown}"
                ))
            );
        }
        assert!(seconds(86_401.0, 0, MAX_LOCK_WAIT_SECS, "lockWaitSecs").is_err());
    }
}
