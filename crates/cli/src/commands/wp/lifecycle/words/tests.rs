//! The WordPress user reads as `apvm site test` shows it (the other words
//! are the library's, tested there).

use super::*;

#[test]
fn the_wordpress_user_reads_as_in_site_test() {
    let picked = SiteUser::User(WpUserSummary {
        id: 1,
        login: Some("admin".into()),
        source: "picked",
    });
    assert_eq!(picked.text(), "admin (#1, picked)");
    assert_eq!(picked.summary().map(|user| user.id), Some(1));
    let configured = SiteUser::User(WpUserSummary {
        id: 7,
        login: None,
        source: "configured",
    });
    assert_eq!(configured.text(), "#7 (wp_user)");
    assert_eq!(SiteUser::Off.text(), "none (wp_user: false)");
    assert_eq!(SiteUser::Missing.text(), "none (wp_user_missing)");
    assert_eq!(SiteUser::Off.summary(), None);
    assert_eq!(SiteUser::Missing.summary(), None);
    assert_eq!(SiteUser::of(&PlanUser::Off), Some(SiteUser::Off));
    assert_eq!(SiteUser::of(&PlanUser::Missing), Some(SiteUser::Missing));
    // Logins are data: escaped when shown.
    let odd = SiteUser::User(WpUserSummary {
        id: 2,
        login: Some("ad\u{202e}min".into()),
        source: "picked",
    });
    assert_eq!(odd.text(), r"ad\u{202e}min (#2, picked)");
}
