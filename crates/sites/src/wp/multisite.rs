//! Multisite facts (plan §6.11), as the constant snippets read them
//! ([`PLUGIN_HEADERS`](super::snippets::PLUGIN_HEADERS),
//! [`SUBSITE_ACTIVATIONS`](super::snippets::SUBSITE_ACTIVATIONS)) and the
//! strict parsers build them ([`parse::plugin_headers`](super::parse::plugin_headers),
//! [`parse::subsite_activations`](super::parse::subsite_activations)):
//!
//! - [`PluginHeaders`]: which plugin files are network-only, so an
//!   activation on a multisite is `--network` exactly when WP-CLI would
//!   network-activate anyway (plan §3.5);
//! - [`SubsiteActivations`]: the plugins each site of the network activated
//!   on its own, so a removal first deactivates them there (a subsite
//!   never keeps an active plugin whose files or data are gone, plan D14).
//!
//! Plugin files are kept as bytes (the snippets print them in hexadecimal),
//! so no name is lost; a lookup takes a main file as `plugin list` printed
//! it. Pure: no I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

/// The headers apvm acts on, per regular plugin file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginHeaders {
    /// Each file's `is_network_only_plugin()`.
    network: BTreeMap<Vec<u8>, bool>,
}

impl PluginHeaders {
    /// Headers from `(file, network-only)` pairs.
    ///
    /// # Arguments
    ///
    /// * `network` - Each plugin file's bytes and whether it is
    ///   network-only
    pub(crate) fn new(network: BTreeMap<Vec<u8>, bool>) -> Self {
        Self { network }
    }

    /// Whether the plugin whose main file is `file` (`akismet/akismet.php`)
    /// is network-only: `None` when the read has no such file (never
    /// guessed either way).
    ///
    /// # Arguments
    ///
    /// * `file` - The main file, as `plugin list` printed it
    pub fn network_only(&self, file: &str) -> Option<bool> {
        self.network.get(file.as_bytes()).copied()
    }

    /// How many plugin files the read lists.
    pub fn len(&self) -> usize {
        self.network.len()
    }

    /// Whether the read lists no plugin.
    pub fn is_empty(&self) -> bool {
        self.network.is_empty()
    }
}

/// One site of a multisite network and the plugins it activated on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subsite {
    /// Its blog ID.
    id: NonZeroU64,
    /// Its URL, when apvm can pass it to WP-CLI as `--url`.
    url: Option<String>,
    /// The files of its `active_plugins`.
    active: BTreeSet<Vec<u8>>,
}

impl Subsite {
    /// A site of the network.
    ///
    /// # Arguments
    ///
    /// * `id` - Its blog ID
    /// * `url` - Its URL, `None` when it breaks apvm's URL rule (it cannot
    ///   be targeted)
    /// * `active` - The files of its `active_plugins`
    pub(crate) fn new(id: NonZeroU64, url: Option<String>, active: BTreeSet<Vec<u8>>) -> Self {
        Self { id, url, active }
    }

    /// Its blog ID.
    pub fn id(&self) -> NonZeroU64 {
        self.id
    }

    /// Its URL (`http://example.com/sub1/`): its `domain` and `path`,
    /// the URL WordPress routes to it (never its `home` option, which may
    /// name another host or path); `None` when apvm cannot pass it as
    /// `--url` (not valid UTF-8, or it breaks the URL rule of plan §7).
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    /// Whether it activated the plugin whose main file is `file` on its
    /// own.
    ///
    /// # Arguments
    ///
    /// * `file` - The main file, as `plugin list` printed it
    pub fn is_active(&self, file: &str) -> bool {
        self.active.contains(file.as_bytes())
    }
}

/// Every site of a multisite network with its own activations, and the
/// site the read ran on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsiteActivations {
    /// The site `--url` selected (`get_current_blog_id()`).
    current: NonZeroU64,
    /// Every site, by ID.
    sites: Vec<Subsite>,
}

impl SubsiteActivations {
    /// The network's sites, `current` among them.
    ///
    /// # Arguments
    ///
    /// * `current` - The site the read ran on
    /// * `sites` - Every site
    ///
    /// # Errors
    ///
    /// Why the read contradicts itself: two sites with one ID, or
    /// `current` missing.
    pub(crate) fn new(
        current: NonZeroU64,
        mut sites: Vec<Subsite>,
    ) -> std::result::Result<Self, String> {
        sites.sort_by_key(|site| site.id);
        if let Some(pair) = sites.windows(2).find(|pair| pair[0].id == pair[1].id) {
            return Err(format!("lists site {} twice", pair[0].id));
        }
        if !sites.iter().any(|site| site.id == current) {
            return Err(format!("does not list its current site {current}"));
        }
        Ok(Self { current, sites })
    }

    /// The site the read ran on: the one `plugin list` describes.
    pub fn current(&self) -> NonZeroU64 {
        self.current
    }

    /// Every site, by ID.
    pub fn sites(&self) -> &[Subsite] {
        &self.sites
    }

    /// The site with blog ID `id`.
    ///
    /// # Arguments
    ///
    /// * `id` - The blog ID
    pub fn site(&self, id: NonZeroU64) -> Option<&Subsite> {
        self.sites.iter().find(|site| site.id == id)
    }

    /// The other sites that activated the plugin whose main file is `file`
    /// on their own, by ID (the current site's activation is in `plugin
    /// list`'s status).
    ///
    /// # Arguments
    ///
    /// * `file` - The main file, as `plugin list` printed it
    pub fn active_elsewhere<'a>(&'a self, file: &'a str) -> impl Iterator<Item = &'a Subsite> {
        self.sites
            .iter()
            .filter(move |site| site.id != self.current && site.is_active(file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blog ID `n`.
    fn id(n: u64) -> NonZeroU64 {
        NonZeroU64::new(n).unwrap()
    }

    /// Site `n` at `/s<n>/`, activating `files`.
    fn site(n: u64, files: &[&str]) -> Subsite {
        let active = files.iter().map(|f| f.as_bytes().to_vec()).collect();
        Subsite::new(id(n), Some(format!("http://example.com/s{n}/")), active)
    }

    #[test]
    fn headers_answer_only_for_files_they_read() {
        let headers = PluginHeaders::new(BTreeMap::from([
            (b"net/net.php".to_vec(), true),
            (b"plain.php".to_vec(), false),
        ]));
        assert_eq!(headers.network_only("net/net.php"), Some(true));
        assert_eq!(headers.network_only("plain.php"), Some(false));
        assert_eq!(headers.network_only("other/other.php"), None);
        assert_eq!((headers.len(), headers.is_empty()), (2, false));
        assert!(PluginHeaders::default().is_empty());
    }

    #[test]
    fn activations_elsewhere_leave_out_the_current_site() {
        let network = SubsiteActivations::new(
            id(2),
            vec![
                site(3, &["a/a.php"]),
                site(1, &["a/a.php", "b.php"]),
                site(2, &["a/a.php"]),
            ],
        )
        .unwrap();
        // Sorted by ID, the current one left out.
        let ids: Vec<u64> = network
            .active_elsewhere("a/a.php")
            .map(|s| s.id().get())
            .collect();
        assert_eq!(ids, [1, 3]);
        assert_eq!(network.active_elsewhere("b.php").count(), 1);
        assert_eq!(network.active_elsewhere("c.php").count(), 0);
        assert_eq!(network.current(), id(2));
        assert_eq!(network.sites().len(), 3);
        assert_eq!(
            network.site(id(3)).and_then(Subsite::url),
            Some("http://example.com/s3/")
        );
        assert!(network.site(id(9)).is_none());
    }

    #[test]
    fn a_read_that_contradicts_itself_is_refused() {
        assert_eq!(
            SubsiteActivations::new(id(1), vec![site(1, &[]), site(1, &[])]),
            Err("lists site 1 twice".into())
        );
        assert_eq!(
            SubsiteActivations::new(id(4), vec![site(1, &[])]),
            Err("does not list its current site 4".into())
        );
        assert!(SubsiteActivations::new(id(1), vec![]).is_err());
    }

    #[test]
    fn file_names_match_exactly() {
        let subsite = site(2, &["a/a.php"]);
        assert!(subsite.is_active("a/a.php"));
        assert!(!subsite.is_active("A/a.php") && !subsite.is_active("a/a.php "));
        let unnamed = Subsite::new(id(5), None, BTreeSet::new());
        assert_eq!(unnamed.url(), None);
    }
}
