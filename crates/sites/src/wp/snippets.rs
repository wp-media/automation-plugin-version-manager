//! The PHP apvm runs with `wp eval`: compile-time constants only (plan
//! §10, T1: "`wp eval` only with compile-time constant snippets", `wp run`
//! aside). No snippet takes a value from a caller, the inventory or the
//! site: whatever varies is read by the snippet inside WordPress, and its
//! output is parsed strictly ([`parse`](super::parse)).
//!
//! - [`SITE_FACTS`]: plan §6.2 step W.
//! - [`REGULAR_PLUGINS`]: the regular plugins as WordPress's
//!   `get_plugins()` sees them, to resolve a
//!   [`Lookup::Shadowed`](super::Lookup::Shadowed).
//! - [`PLUGIN_HEADERS`]: the headers apvm acts on (`Network`, §6.11).
//! - [`SUBSITE_ACTIVATIONS`]: each subsite's own activations (§6.11).
//!
//! WP-CLI's `--exec` stays reserved for the hermetic umask (§6.1 item 5):
//! a snippet is always `eval`'s positional argument, never `--exec`.

/// The facts of probe step W (plan §6.2), printed as one JSON object:
///
/// | Key | Value |
/// |---|---|
/// | `wp_cli_version` | `WP_CLI_VERSION` (proves `wp_cli` really is WP-CLI) |
/// | `php_version` | `PHP_VERSION` |
/// | `wp_version` | `get_bloginfo( 'version' )` |
/// | `multisite` | `is_multisite()` |
/// | `plugin_dir` | `WP_PLUGIN_DIR` |
/// | `plugin_dir_realpath` | `realpath( WP_PLUGIN_DIR )`, `null` when it fails (step O compares it with step H's path) |
/// | `content_dir` | `WP_CONTENT_DIR` |
/// | `content_dir_realpath` | `realpath( WP_CONTENT_DIR )`, `null` when it fails (step C's space and write checks use the canonical directory) |
/// | `siteurl`, `home` | the options (`siteurl` ≠ the site's `url` is a warning, step C) |
/// | `disallow_file_mods` | `DISALLOW_FILE_MODS` defined and true (§6.7) |
/// | `wp_user` | the WordPress user (§6.16): `{"current", "current_login", "current_eligible", "pick", "pick_login"}` |
///
/// `wp_user`: `current` is `get_current_user_id()` (0 without `--user`),
/// `current_login` its login (`null` without one), `current_eligible`
/// whether it may act on plugins; `pick` and `pick_login` the user apvm
/// picks when the site sets no `wp_user` (`null` when none is eligible).
/// Eligible: on a single site, `WP_User->allcaps` (role grants overlaid
/// with the user's own, unmapped, so `DISALLOW_FILE_MODS` hides no admin)
/// grants `activate_plugins`, `install_plugins` and `delete_plugins`; on
/// multisite, a login listed by `get_super_admins()`. Never `user_can()`,
/// which maps those capabilities to `do_not_allow` (§3.6). The pick: on a
/// single site, among the first 100 users (by ID) of the roles that grant
/// all three, the first eligible one; on multisite, the lowest-ID eligible
/// user among the listed logins (a login without a user, or one that only
/// matches a user case-insensitively, is skipped). Nested arrays are
/// built with `array_combine`, so every `'<key>' =>` of the snippet is a
/// top-level fact (the key tests count them).
///
/// `JSON_PARTIAL_OUTPUT_ON_ERROR` turns a value `json_encode` cannot encode
/// (a path that is not valid UTF-8) into `null`, which the parser refuses
/// for every key but the two realpaths, instead of the whole object
/// becoming an empty output. One line, no `<?php` (`eval` takes code), and
/// no NUL, so it passes [`WpCli::arg`](crate::remote::WpCli::arg) and is
/// quoted like any argument. Run it with `--skip-plugins --skip-themes`
/// ([`WpCommand::site_facts`](super::WpCommand::site_facts)).
pub const SITE_FACTS: &str = concat!(
    "$apvm_dir = realpath( WP_PLUGIN_DIR ); ",
    "$apvm_content = realpath( WP_CONTENT_DIR ); ",
    // The WordPress user (§6.16).
    "$apvm_caps = array( 'activate_plugins', 'install_plugins', 'delete_plugins' ); ",
    "$apvm_ms = is_multisite(); ",
    "$apvm_admins = $apvm_ms ? (array) get_super_admins() : array(); ",
    "$apvm_eligible = function ( $u ) use ( $apvm_caps, $apvm_ms, $apvm_admins ) { ",
    "if ( ! $u || ! $u->exists() ) { return false; } ",
    "if ( $apvm_ms ) { return in_array( $u->user_login, $apvm_admins, true ); } ",
    "foreach ( $apvm_caps as $c ) { if ( empty( $u->allcaps[ $c ] ) ) { return false; } } ",
    "return true; }; ",
    "$apvm_current = wp_get_current_user(); ",
    "$apvm_pick = null; ",
    "if ( $apvm_ms ) { foreach ( $apvm_admins as $apvm_login ) { ",
    "$apvm_u = get_user_by( 'login', $apvm_login ); ",
    // `get_user_by()` matches the login case-insensitively (the column's
    // collation) while eligibility, like `is_super_admin()`, compares it
    // exactly: the pick must pass the same check `current_eligible` does.
    "if ( $apvm_eligible( $apvm_u ) && ( null === $apvm_pick || $apvm_u->ID < $apvm_pick->ID ) ) { $apvm_pick = $apvm_u; } ",
    "} } else { $apvm_roles = array(); ",
    "foreach ( wp_roles()->role_objects as $apvm_name => $apvm_role ) { $apvm_all = true; ",
    "foreach ( $apvm_caps as $c ) { $apvm_all = $apvm_all && $apvm_role->has_cap( $c ); } ",
    "if ( $apvm_all ) { $apvm_roles[] = $apvm_name; } } ",
    "if ( $apvm_roles ) { foreach ( get_users( array_combine( ",
    "array( 'role__in', 'orderby', 'order', 'number' ), ",
    "array( $apvm_roles, 'ID', 'ASC', 100 ) ) ) as $apvm_u ) { ",
    "if ( $apvm_eligible( $apvm_u ) ) { $apvm_pick = $apvm_u; break; } } } } ",
    "echo json_encode( array( ",
    "'wp_cli_version' => WP_CLI_VERSION, ",
    "'php_version' => PHP_VERSION, ",
    "'wp_version' => get_bloginfo( 'version' ), ",
    "'multisite' => is_multisite(), ",
    "'plugin_dir' => WP_PLUGIN_DIR, ",
    "'plugin_dir_realpath' => false === $apvm_dir ? null : $apvm_dir, ",
    "'content_dir' => WP_CONTENT_DIR, ",
    "'content_dir_realpath' => false === $apvm_content ? null : $apvm_content, ",
    "'siteurl' => get_option( 'siteurl' ), ",
    "'home' => get_option( 'home' ), ",
    "'disallow_file_mods' => defined( 'DISALLOW_FILE_MODS' ) && DISALLOW_FILE_MODS, ",
    "'wp_user' => array_combine( ",
    "array( 'current', 'current_login', 'current_eligible', 'pick', 'pick_login' ), ",
    "array( (int) $apvm_current->ID, ",
    "$apvm_current->exists() ? $apvm_current->user_login : null, ",
    "$apvm_eligible( $apvm_current ), ",
    "$apvm_pick ? (int) $apvm_pick->ID : null, ",
    "$apvm_pick ? $apvm_pick->user_login : null ) ) ",
    "), JSON_PARTIAL_OUTPUT_ON_ERROR );",
);

/// The keys [`SITE_FACTS`] prints, in order: the parser's tests check that
/// it accepts exactly these.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const SITE_FACTS_KEYS: [&str; 12] = [
    "wp_cli_version",
    "php_version",
    "wp_version",
    "multisite",
    "plugin_dir",
    "plugin_dir_realpath",
    "content_dir",
    "content_dir_realpath",
    "siteurl",
    "home",
    "disallow_file_mods",
    "wp_user",
];

/// The keys of [`SITE_FACTS`]'s `wp_user` object, in order: the snippet's
/// and the parser's tests check them.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const WP_USER_KEYS: [&str; 5] = [
    "current",
    "current_login",
    "current_eligible",
    "pick",
    "pick_login",
];

/// Every regular plugin file WordPress's `get_plugins()` finds, printed in
/// `plugin list`'s row shape plus one field: `name` (WP-CLI's
/// `get_plugin_name()`: the folder, or the file without `.php`), `status`
/// (WP-CLI's `get_status()`: `active-network` checked before `active`,
/// since `is_plugin_active()` is also true for a network-active plugin),
/// `version` and `title` (the `Version` and `Plugin Name` headers), `file`,
/// and `file_hex`, the file name's bytes in hexadecimal: lossless, so a
/// file name that is not valid UTF-8 (printed as `null` in `file`) is
/// still known (see [`Lookup::Unreadable`](super::Lookup::Unreadable)).
///
/// Unlike `plugin list`, no must-use plugin or drop-in can replace a row
/// here (see [`Lookup::Shadowed`](super::Lookup::Shadowed)).
/// `--skip-plugins` does not change the statuses (WP-CLI removes its
/// filter once plugins are loaded; verified with WP-CLI 2.12.0).
///
/// It reads the raw `get_plugins()`, while WP-CLI's fetcher and `plugin
/// list` read `apply_filters( 'all_plugins', get_plugins() )`. Under
/// `--skip-plugins` only must-use plugins and drop-ins can filter it, and
/// they are site code that can falsify any read (plan §10, known limits).
/// A filter that hides a plugin leaves it here, so a slug that resolves to
/// it alone makes WP-CLI fail with "could not be found" (nothing acts on
/// another plugin, and the verification read reports it). An entry a filter
/// adds is not here, but the fetcher can still take it: `activate` refuses
/// it (`validate_plugin` reads the unfiltered list), while `uninstall` and
/// `delete` act on its `dirname`. Only a deliberate filter in site code
/// does that, which can falsify any read anyway. Run it with
/// `--skip-plugins --skip-themes`
/// ([`WpCommand::regular_plugins`](super::WpCommand::regular_plugins)).
pub const REGULAR_PLUGINS: &str = concat!(
    "if ( ! function_exists( 'get_plugins' ) ) { require_once ABSPATH . 'wp-admin/includes/plugin.php'; } ",
    "$apvm_rows = array(); ",
    "foreach ( get_plugins() as $apvm_file => $apvm_data ) { ",
    "$apvm_rows[] = array( ",
    "'name' => false === strpos( $apvm_file, '/' ) ? basename( $apvm_file, '.php' ) : dirname( $apvm_file ), ",
    "'status' => is_plugin_active_for_network( $apvm_file ) ? 'active-network' ",
    ": ( is_plugin_active( $apvm_file ) ? 'active' : 'inactive' ), ",
    "'version' => $apvm_data['Version'], ",
    "'file' => $apvm_file, ",
    "'title' => $apvm_data['Name'], ",
    "'file_hex' => bin2hex( $apvm_file ) ",
    "); } ",
    "echo json_encode( $apvm_rows, JSON_PARTIAL_OUTPUT_ON_ERROR );",
);

/// For every regular plugin file `get_plugins()` finds, the headers apvm
/// acts on, as `[{"file_hex", "network"}, …]`: `file_hex` is the file
/// name's bytes in hexadecimal (lossless, as in [`REGULAR_PLUGINS`]), and
/// `network` is WordPress's own `is_network_only_plugin()`, the check
/// WP-CLI's `plugin activate` uses to network-activate a plugin whatever
/// its flags (`Network: true`, or the deprecated `Site Wide Only`; plan
/// §3.5, §6.11). Run it with `--skip-plugins --skip-themes`
/// ([`WpCommand::plugin_headers`](super::WpCommand::plugin_headers)).
pub const PLUGIN_HEADERS: &str = concat!(
    "if ( ! function_exists( 'get_plugins' ) ) { require_once ABSPATH . 'wp-admin/includes/plugin.php'; } ",
    "$apvm_rows = array(); ",
    "foreach ( get_plugins() as $apvm_file => $apvm_data ) { ",
    "$apvm_rows[] = array( ",
    "'file_hex' => bin2hex( $apvm_file ), ",
    "'network' => is_network_only_plugin( $apvm_file ) ",
    "); } ",
    "echo json_encode( $apvm_rows );",
);

/// Each site of a multisite network and the plugins activated on it alone
/// (its `active_plugins` option; network activations are
/// `active_sitewide_plugins`, which `plugin list` already shows as
/// `active-network`), as `{"current", "sites": [{"id", "url",
/// "active_hex"}, …]}`:
///
/// - `current`: `get_current_blog_id()`, the site `--url` selected (the
///   one `plugin list` describes; WordPress loads the main site for a URL
///   whose path matches no site);
/// - `sites`: every row of the `blogs` table (every network; archived,
///   spam and deleted sites included, since their options still name
///   plugins), by ID;
/// - `url`: the URL WordPress routes to that site, its `domain` and
///   `path` (with `siteurl`'s scheme, `http` unless `https`), so `--url`
///   loads it; never `home`, which may name another host or path (`null`
///   when not valid UTF-8);
/// - `active_hex`: the non-empty string entries of the site's
///   `active_plugins`, in hexadecimal (lossless): `is_plugin_active()`
///   compares strictly, so nothing else names a plugin.
///
/// A query that fails (a missing or damaged options table) ends the read
/// with `Error: …` and exit 1, never an empty list read as "not active";
/// `$wpdb`'s own error printing is suppressed so stdout stays one JSON
/// line. Options are read with `$wpdb` (one query per site, from its own
/// `<prefix><id>_options` table, `maybe_unserialize`d), never through
/// `switch_to_blog()` or the object cache, which would keep every site's
/// options in memory and could serve stale values from a persistent
/// cache; `pre_option_*`/`option_*` filters are not applied (only
/// must-use plugins could add them under `--skip-plugins`). On a single
/// site it prints `Error: not a multisite` and exits 1, never an empty
/// list. Run it with `--skip-plugins --skip-themes`
/// ([`WpCommand::subsite_activations`](super::WpCommand::subsite_activations)).
pub const SUBSITE_ACTIVATIONS: &str = concat!(
    "if ( ! is_multisite() ) { WP_CLI::error( 'not a multisite' ); } ",
    "global $wpdb; ",
    "$wpdb->suppress_errors( true ); ",
    "$apvm_sites = array(); ",
    "$apvm_blogs = $wpdb->get_results( 'SELECT blog_id, domain, path FROM ' . $wpdb->blogs . ' ORDER BY blog_id' ); ",
    "if ( '' !== $wpdb->last_error ) { WP_CLI::error( 'the sites cannot be read: ' . $wpdb->last_error ); } ",
    "foreach ( $apvm_blogs as $apvm_blog ) { ",
    "$apvm_options = array(); ",
    "$apvm_rows = $wpdb->get_results( $wpdb->prepare( 'SELECT option_name, option_value FROM ' . $wpdb->get_blog_prefix( $apvm_blog->blog_id ) . 'options WHERE option_name IN ( %s, %s )', 'active_plugins', 'siteurl' ) ); ",
    "if ( '' !== $wpdb->last_error ) { WP_CLI::error( 'site ' . $apvm_blog->blog_id . ' cannot be read: ' . $wpdb->last_error ); } ",
    "foreach ( $apvm_rows as $apvm_row ) { ",
    "$apvm_options[ $apvm_row->option_name ] = $apvm_row->option_value; } ",
    "$apvm_active = array(); ",
    "foreach ( (array) ( isset( $apvm_options['active_plugins'] ) ? maybe_unserialize( $apvm_options['active_plugins'] ) : array() ) as $apvm_file ) { ",
    "if ( is_string( $apvm_file ) && '' !== $apvm_file ) { $apvm_active[] = bin2hex( $apvm_file ); } } ",
    "$apvm_scheme = isset( $apvm_options['siteurl'] ) ? parse_url( $apvm_options['siteurl'], PHP_URL_SCHEME ) : null; ",
    "$apvm_sites[] = array( ",
    "'id' => (int) $apvm_blog->blog_id, ",
    "'url' => ( 'https' === $apvm_scheme ? 'https' : 'http' ) . '://' . $apvm_blog->domain . $apvm_blog->path, ",
    "'active_hex' => $apvm_active ",
    "); } ",
    "echo json_encode( array( ",
    "'current' => get_current_blog_id(), ",
    "'sites' => $apvm_sites ",
    "), JSON_PARTIAL_OUTPUT_ON_ERROR );",
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allowlist;

    /// Every snippet.
    const SNIPPETS: [&str; 4] = [
        SITE_FACTS,
        REGULAR_PLUGINS,
        PLUGIN_HEADERS,
        SUBSITE_ACTIVATIONS,
    ];

    /// Check that `snippet` prints each of `keys` once, in order.
    ///
    /// # Arguments
    ///
    /// * `snippet` - The PHP
    /// * `keys` - The keys it must print
    fn prints_keys_in_order(snippet: &str, keys: &[&str]) {
        let mut from = 0;
        for key in keys {
            let quoted = format!("'{key}' =>");
            assert_eq!(snippet.matches(&quoted).count(), 1, "{key}");
            let at = snippet.find(&quoted).unwrap();
            assert!(at > from, "{key} is out of order");
            from = at;
        }
        assert_eq!(snippet.matches("' =>").count(), keys.len());
    }

    #[test]
    fn snippets_are_one_safe_eval_argument_each() {
        for snippet in SNIPPETS {
            assert!(!snippet.contains(['\n', '\r', '\0']));
            assert!(!snippet.contains("<?"));
            assert!(!snippet.starts_with('-') && !snippet.starts_with('@'));
            assert_eq!(allowlist::wp_cli_arg(snippet, false), Ok(()));
            assert!(snippet.ends_with(';'));
        }
    }

    #[test]
    fn snippets_print_every_key_once_in_order() {
        prints_keys_in_order(SITE_FACTS, &SITE_FACTS_KEYS);
        // The `plugin list` row shape, plus the lossless file name.
        prints_keys_in_order(
            REGULAR_PLUGINS,
            &["name", "status", "version", "file", "title", "file_hex"],
        );
        prints_keys_in_order(PLUGIN_HEADERS, &["file_hex", "network"]);
        prints_keys_in_order(
            SUBSITE_ACTIVATIONS,
            &["id", "url", "active_hex", "current", "sites"],
        );
    }

    #[test]
    fn multisite_snippets_read_what_wordpress_and_wp_cli_read() {
        // WP-CLI's own check for a network-only plugin.
        assert!(PLUGIN_HEADERS.contains("'network' => is_network_only_plugin( $apvm_file )"));
        // Every site of every network, unbounded.
        assert!(SUBSITE_ACTIVATIONS.contains(
            "$wpdb->get_results( 'SELECT blog_id, domain, path FROM ' . $wpdb->blogs . ' ORDER BY blog_id' )"
        ));
        // Every query's failure ends the read (never an empty list), and
        // wpdb prints nothing of its own on stdout.
        assert_eq!(
            SUBSITE_ACTIVATIONS
                .matches("if ( '' !== $wpdb->last_error ) { WP_CLI::error( ")
                .count(),
            SUBSITE_ACTIVATIONS.matches("$wpdb->get_results(").count()
        );
        assert_eq!(
            SUBSITE_ACTIVATIONS.matches("$wpdb->get_results(").count(),
            2
        );
        assert!(SUBSITE_ACTIVATIONS.contains("global $wpdb; $wpdb->suppress_errors( true ); "));
        // The URL WordPress routes: domain and path, never `home`.
        assert!(SUBSITE_ACTIVATIONS.contains(
            "'url' => ( 'https' === $apvm_scheme ? 'https' : 'http' ) . '://' . $apvm_blog->domain . $apvm_blog->path"
        ));
        assert!(!SUBSITE_ACTIVATIONS.contains("home"));
        // Each site's own options table, no cache, the serialized value.
        assert!(SUBSITE_ACTIVATIONS.contains("$wpdb->get_blog_prefix( $apvm_blog->blog_id ) . 'options WHERE option_name IN ( %s, %s )', 'active_plugins', 'siteurl'"));
        assert!(
            SUBSITE_ACTIVATIONS.contains("maybe_unserialize( $apvm_options['active_plugins'] )")
        );
        for cached in [
            "switch_to_blog",
            "get_blog_option",
            "get_option",
            "get_sites",
        ] {
            assert!(!SUBSITE_ACTIVATIONS.contains(cached), "{cached}");
        }
        // Lossless plugin files; no empty name (none names a plugin).
        assert!(SUBSITE_ACTIVATIONS.contains(
            "if ( is_string( $apvm_file ) && '' !== $apvm_file ) { $apvm_active[] = bin2hex( $apvm_file ); }"
        ));
        // A single site is an error, never an empty network.
        assert!(SUBSITE_ACTIVATIONS.starts_with("if ( ! is_multisite() ) { WP_CLI::error("));
    }

    #[test]
    fn site_facts_reads_the_wordpress_user_without_user_can() {
        // The nested keys, in order, as array_combine's key list.
        let keys = WP_USER_KEYS.map(|key| format!("'{key}'")).join(", ");
        assert!(SITE_FACTS.contains(&format!("array_combine( array( {keys} )")));
        // Eligibility reads allcaps or the super admin list, never the
        // mapped capabilities (plan §3.6).
        assert!(!SITE_FACTS.contains("user_can") && !SITE_FACTS.contains("current_user_can"));
        assert!(SITE_FACTS.contains("empty( $u->allcaps[ $c ] )"));
        assert!(SITE_FACTS.contains("in_array( $u->user_login, $apvm_admins, true )"));
        // The multisite pick passes the same check, not just
        // `get_user_by()`, which matches a login in any case.
        assert!(SITE_FACTS.contains(
            "$apvm_u = get_user_by( 'login', $apvm_login ); if ( $apvm_eligible( $apvm_u ) && "
        ));
        for cap in ["activate_plugins", "install_plugins", "delete_plugins"] {
            assert_eq!(SITE_FACTS.matches(&format!("'{cap}'")).count(), 1, "{cap}");
        }
        // The pick: lowest IDs first, bounded, and only roles that grant
        // every capability.
        assert!(SITE_FACTS.contains("array( $apvm_roles, 'ID', 'ASC', 100 )"));
        assert!(SITE_FACTS.contains("if ( $apvm_roles ) {"));
    }

    #[test]
    fn regular_plugins_checks_network_activation_first() {
        // `is_plugin_active()` is true for a network-active plugin too.
        let network = REGULAR_PLUGINS
            .find("is_plugin_active_for_network( $apvm_file ) ? 'active-network'")
            .unwrap();
        let site = REGULAR_PLUGINS
            .find("is_plugin_active( $apvm_file ) ? 'active'")
            .unwrap();
        assert!(network < site);
        assert!(REGULAR_PLUGINS.contains("'file_hex' => bin2hex( $apvm_file )"));
    }

    #[test]
    fn snippets_balance_their_brackets_and_quotes() {
        for snippet in SNIPPETS {
            let count = |c: char| snippet.matches(c).count();
            assert_eq!(count('('), count(')'));
            assert_eq!(count('{'), count('}'));
            assert_eq!(count('['), count(']'));
            assert_eq!(count('\'') % 2, 0);
            assert!(!snippet.contains('"'));
        }
    }
}
