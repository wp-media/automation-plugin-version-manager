//! Parsers of the multisite snippets (plan §6.11): [`plugin_headers`] and
//! [`subsite_activations`]. Same rules as every parser here: one JSON
//! line, exactly the keys the snippet prints, every value checked; a read
//! that cannot be trusted is refused, never filled in.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use serde::Deserialize;

use super::{
    Object, OutputDefect, Parsed, decode_hex, decode_json, invalid_field, nullable, parse,
};
use crate::allowlist;
use crate::error::Result;
use crate::wp::CommandOutput;
use crate::wp::command::CommandKind;
use crate::wp::multisite::{PluginHeaders, Subsite, SubsiteActivations};

/// One [`PLUGIN_HEADERS`](crate::wp::snippets::PLUGIN_HEADERS) row as
/// printed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHeaders {
    /// `bin2hex( $file )`.
    file_hex: String,
    /// `is_network_only_plugin( $file )`.
    network: bool,
}

/// [`SUBSITE_ACTIVATIONS`](crate::wp::snippets::SUBSITE_ACTIVATIONS) as
/// printed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNetwork {
    /// `get_current_blog_id()`.
    current: u64,
    /// Every site.
    sites: Vec<Object<RawSubsite>>,
}

/// One site of [`RawNetwork`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSubsite {
    /// Its blog ID.
    id: u64,
    /// Its URL, `null` when not valid UTF-8.
    #[serde(deserialize_with = "nullable")]
    url: Option<String>,
    /// Its `active_plugins` files, in hexadecimal.
    active_hex: Vec<String>,
}

/// Read [`WpCommand::plugin_headers`](crate::wp::WpCommand::plugin_headers)'s
/// output: `[{"file_hex": "<hex>", "network": <bool>}, …]`.
///
/// # Arguments
///
/// * `output` - What the command printed
///
/// # Errors
///
/// [`Error::WpOutput`](crate::Error::WpOutput) (`wp_command_failed`) with
/// the [`OutputDefect`]: a `file_hex` that is not lowercase hexadecimal,
/// or one file listed twice (`get_plugins()` is keyed by file).
pub fn plugin_headers(output: &CommandOutput<'_>) -> Result<Parsed<PluginHeaders>> {
    parse(CommandKind::PluginHeaders, output, |payload| {
        let rows: Vec<Object<RawHeaders>> = decode_json(payload, b'[')?;
        let mut network = BTreeMap::new();
        for (index, Object(row)) in rows.into_iter().enumerate() {
            let invalid = |reason: &str| OutputDefect::InvalidRow {
                index,
                reason: reason.into(),
            };
            let file = plugin_file(&row.file_hex).ok_or_else(|| {
                invalid("has a file_hex that is not a lowercase hexadecimal name")
            })?;
            if network.insert(file, row.network).is_some() {
                return Err(invalid("repeats a plugin file"));
            }
        }
        Ok(PluginHeaders::new(network))
    })
}

/// Read [`WpCommand::subsite_activations`](crate::wp::WpCommand::subsite_activations)'s
/// output: `{"current": <id>, "sites": [{"id", "url", "active_hex"}, …]}`.
/// A site's URL that apvm cannot pass as `--url` (`null`, or one breaking
/// plan §7's rule) is kept as none ([`Subsite::url`]): it fails only a
/// plan that must target that site, not the whole read.
///
/// # Arguments
///
/// * `output` - What the command printed
///
/// # Errors
///
/// [`Error::WpOutput`](crate::Error::WpOutput) (`wp_command_failed`) with
/// the [`OutputDefect`]: a blog ID of 0, a file that is not lowercase
/// hexadecimal, a site listed twice, the current site missing, or exit 1
/// on a site that is not a multisite (`Error: not a multisite`).
pub fn subsite_activations(output: &CommandOutput<'_>) -> Result<Parsed<SubsiteActivations>> {
    parse(CommandKind::SubsiteActivations, output, |payload| {
        let Object(raw) = decode_json::<Object<RawNetwork>>(payload, b'{')?;
        let current = blog_id("current", raw.current)?;
        let sites = raw
            .sites
            .into_iter()
            .map(|Object(site)| subsite(site))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        SubsiteActivations::new(current, sites)
            .map_err(|reason| OutputDefect::InvalidList { reason })
    })
}

/// One site, checked.
///
/// # Arguments
///
/// * `raw` - The decoded site
fn subsite(raw: RawSubsite) -> std::result::Result<Subsite, OutputDefect> {
    let id = blog_id("id", raw.id)?;
    let active = raw
        .active_hex
        .iter()
        .map(|hex| plugin_file(hex))
        .collect::<Option<BTreeSet<Vec<u8>>>>()
        .ok_or_else(|| {
            invalid_field(
                "active_hex",
                format!("of site {id} holds a value that is not a lowercase hexadecimal name"),
            )
        })?;
    let url = raw.url.filter(|url| allowlist::url(url).is_ok());
    Ok(Subsite::new(id, url, active))
}

/// A plugin file's bytes from `bin2hex`: lowercase hexadecimal, not
/// empty (no plugin file has an empty name).
///
/// # Arguments
///
/// * `hex` - The printed value
fn plugin_file(hex: &str) -> Option<Vec<u8>> {
    decode_hex(hex).filter(|file| !file.is_empty())
}

/// A blog ID: WordPress numbers sites from 1.
///
/// # Arguments
///
/// * `field` - The key, for the error
/// * `value` - The printed ID
fn blog_id(field: &'static str, value: u64) -> std::result::Result<NonZeroU64, OutputDefect> {
    NonZeroU64::new(value).ok_or_else(|| invalid_field(field, "is 0, which is no blog ID"))
}
