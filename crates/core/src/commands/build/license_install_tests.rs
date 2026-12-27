//! Licensed installs ([`BuildPackageRequest::license`]) through the real
//! [`Apvm::install_build`]: the site gets the licensed zip, and afterwards
//! the key is nowhere, however the install ended. Here for the fixtures of
//! licensed builds; the site is apvm-sites' fake one.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use apvm_config::Config;
use apvm_sites::ops::model::IfInstalled;
use apvm_sites::ops::report::Outcome;
use apvm_sites::test_support::{self, FakeSite};
use apvm_sites::{PluginPackage, SiteEvent, Targets, VariantDetection};

use super::license_tests::{
    EMAIL, FILES, KEY, LICENSED, Lab, STALL, files_holding, holds, names_in, reseller, zip_of,
};
use super::stop_tests::in_own_temp_of;
use crate::build::ArtifactOrigin;
use crate::build::progress::{BuildEvent, ClosureReporter, NullReporter};
use crate::commands::{ForkApproval, LocalSource};
use crate::deploy::{BuildPackageRequest, DeployError, InstallBuildOutcome, InstallBuildRequest};
use crate::error::{Error, Result};
use crate::process::test_support::runtime;
use crate::{Apvm, BuildLimits};

/// A [`Lab`] that builds the stand-in for WP Rocket at version `1.0.0`, with
/// `headers` (whole lines) added to its main file's.
fn plugin(headers: &str) -> Lab {
    let main = format!("<?php\n/*\n * Plugin Name: WP Rocket\n * Version: 1.0.0\n{headers} */\n");
    Lab::packaging(&zip_of(&[("wp-rocket/wp-rocket.php", &main), FILES[1]]))
}

/// Check that `text` has neither the key nor the email of [`reseller`].
fn assert_no_secret(text: &str) {
    assert!(!text.contains(KEY) && !text.contains(EMAIL), "{text}");
}

/// Whether `text` has 64 hex digits in a row, as a SHA-256.
fn has_hash(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .any(|digits| digits.len() >= 64)
}

/// Check that no file in this process's temp directory has the key, and that
/// no private folder of apvm is left there.
fn assert_nothing_left(when: &str) {
    let temp = std::env::temp_dir();
    let holding = files_holding(&temp, KEY);
    assert!(holding.is_empty(), "{when}: {holding:?}");
    let folders = names_in(&temp).into_iter();
    let folders: Vec<_> = folders.filter(|name| name.starts_with("apvm-")).collect();
    assert!(folders.is_empty(), "{when}: {folders:?}");
}

/// What an install did and told.
struct Installed {
    result: Result<InstallBuildOutcome>,
    /// The zips its build delivered.
    delivered: Vec<PathBuf>,
}

/// An instance that knows the project of a [`Lab`], with its cache and its
/// GitHub.
struct Shop {
    lab: Lab,
    apvm: Apvm,
}

impl Shop {
    /// One over `lab`. Needs a runtime's context.
    fn over(mut lab: Lab) -> Self {
        let registry = std::mem::take(&mut lab.fixture.registry);
        let apvm = Apvm {
            config: Config::new(lab.fixture.cache.path().to_path_buf()),
            github: lab.github(),
            registry,
            token_source: None,
        };
        Self { lab, apvm }
    }

    /// A licensed build of `git_ref`, at a version known before the clone.
    fn licensed(git_ref: &str) -> BuildPackageRequest {
        BuildPackageRequest::new("test", git_ref)
            .version(Some("1.0.0".into()))
            .license(Some(reseller()))
    }

    /// Install `build` on `site`, reinstalling what is there. The site
    /// answers the plan, and the apply only when `reachable`. Checks that
    /// each delivered zip is private and has the key, and that nothing told
    /// has the key or the email.
    async fn install(
        &self,
        build: BuildPackageRequest,
        site: &FakeSite,
        reachable: bool,
    ) -> Installed {
        site.queue_probes(1);
        let hints = self.apvm.plugin_hints().unwrap();
        let manager = test_support::manager(&[("shop", site)], hints).unwrap();
        let request = InstallBuildRequest::new(build, Targets::new().with_sites(["shop"]))
            .policy(IfInstalled::Reinstall);
        let delivered = Mutex::new(Vec::new());
        let builds = ClosureReporter::new(|event: &BuildEvent| {
            assert_no_secret(&format!("{event:?}"));
            let BuildEvent::BuildSucceeded { artifacts } = event else {
                return;
            };
            for path in artifacts {
                let mode = std::fs::metadata(path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{path:?}");
                assert!(holds(&std::fs::read(path).unwrap(), KEY), "{path:?}");
            }
            delivered.lock().unwrap().extend(artifacts.iter().cloned());
            if reachable {
                site.queue_probes(1);
            }
        });
        let sites = apvm_sites::ClosureReporter::new(|event: &SiteEvent| {
            let told = format!("{event:?}");
            assert_no_secret(&told);
            // The key could be guessed from the zip's hash.
            assert!(!has_hash(&told), "{told}");
        });
        let result = self
            .apvm
            .install_build(&manager, request, &builds, &sites)
            .await;
        match &result {
            Ok(outcome) => assert_no_secret(&format!("{outcome:?}")),
            Err(error) => assert_no_secret(&format!("{error} {error:?}")),
        }
        assert_no_secret(&format!("{:?}", site.ops()));
        Installed {
            result,
            delivered: delivered.into_inner().unwrap(),
        }
    }
}

/// Run `test`, the body of this module's test `name`, on a runtime in a
/// process of its own with an empty temp directory.
fn alone<F: Future<Output = ()>>(name: &str, test: impl FnOnce() -> F + Send + 'static) {
    in_own_temp_of(module_path!(), name, || {
        runtime().block_on(async { test().await });
    });
}

#[test]
fn an_install_puts_the_licensed_zip_on_the_site_and_leaves_no_key() {
    let name = "an_install_puts_the_licensed_zip_on_the_site_and_leaves_no_key";
    alone(name, async || {
        let shop = Shop::over(plugin(""));
        let local = Some(LocalSource::new(shop.lab.fixture.origin.path()));
        let in_repo = Shop::licensed("HEAD").fork_approval(ForkApproval::Any);
        for (source, build, origin) in [
            (
                "fresh",
                Shop::licensed("branch:main"),
                ArtifactOrigin::Built,
            ),
            (
                "cached",
                Shop::licensed("branch:main"),
                ArtifactOrigin::Cache,
            ),
            ("--repo", in_repo.local(local), ArtifactOrigin::Built),
        ] {
            let site = FakeSite::new(&[]);
            let installed = shop.install(build, &site, true).await;
            let outcome = installed.result.expect(source);

            assert!(outcome.report.ok(), "{source}: {:?}", outcome.report);
            let item = &outcome.report.sites[0].items[0];
            assert_eq!(item.outcome, Outcome::Done, "{source}");
            assert_eq!(site.status("wp-rocket"), "inactive", "{source}");
            assert_eq!(installed.delivered.len(), 1, "{source}");
            assert!(installed.delivered[0].ends_with(LICENSED), "{source}");
            let build = outcome.build.expect(source);
            assert_eq!(build.license.as_deref(), Some("reseller"), "{source}");
            let [artifact] = &build.result.artifacts[..] else {
                panic!("{source}: {:?}", build.result);
            };
            assert_eq!(artifact.filename, LICENSED, "{source}");
            assert_eq!(artifact.origin, origin, "{source}");
            assert_nothing_left(source);
        }
    });
}

#[test]
fn a_package_is_the_licensed_zip_until_it_is_dropped() {
    let name = "a_package_is_the_licensed_zip_until_it_is_dropped";
    alone(name, async || {
        let shop = Shop::over(plugin(""));
        let build = Shop::licensed("branch:main");
        let built = shop.apvm.build_package(build, &NullReporter).await.unwrap();

        let [package] = built.packages() else {
            panic!("{:?}", built.packages());
        };
        // Named by its content, as every package: the file's name adds
        // nothing to its slug, variant or version.
        assert_eq!(package.slug(), "wp-rocket");
        assert_eq!(package.variant(), &VariantDetection::NotApplicable);
        // Its hash could give the key away; that of a plain one is no secret.
        assert!(package.holds_secret());
        let plain = Shop::licensed("branch:main").license(None);
        let plain = shop.apvm.build_package(plain, &NullReporter).await.unwrap();
        assert!(!plain.packages()[0].holds_secret());
        drop(plain);
        assert_eq!(package.headers().version.as_deref(), Some("1.0.0"));
        assert_eq!(package.path(), built.dir().join(LICENSED));
        let mut names = names_in(built.dir());
        names.retain(|name| name.ends_with(".zip"));
        assert_eq!(names, [LICENSED], "the only zip there");
        // The size and SHA-256 an upload is checked against are its own.
        let hints = shop.apvm.plugin_hints().unwrap();
        let again = PluginPackage::inspect(package.path(), &hints).unwrap();
        assert_eq!(package.sha256(), again.sha256());
        assert_eq!(package.size(), built.output().result.artifacts[0].size);
        assert!(holds(&std::fs::read(package.path()).unwrap(), KEY));
        assert_no_secret(&format!("{built:?}"));

        drop(built);
        assert_nothing_left("dropped");
    });
}

#[test]
fn an_approved_retry_keeps_the_license() {
    alone("an_approved_retry_keeps_the_license", async || {
        let shop = Shop::over(plugin(""));
        let asked = Shop::licensed("pr:7");
        let site = FakeSite::new(&[]);
        let refused = shop.install(asked.clone(), &site, false).await;
        let error = refused.result.expect_err("a fork PR");
        let Error::ForkNotApproved {
            commit: Some(commit),
            ..
        } = error
        else {
            panic!("{error:?}");
        };
        assert_nothing_left("refused");

        let approved = asked.fork_approval(ForkApproval::Commit(commit));
        let installed = shop.install(approved, &site, true).await;
        assert!(installed.result.expect("approved").report.ok());
        assert!(installed.delivered[0].ends_with(LICENSED));
        assert_eq!(site.status("wp-rocket"), "inactive");
        assert_nothing_left("approved");
    });
}

#[test]
fn a_failed_install_leaves_no_key() {
    alone("a_failed_install_leaves_no_key", async || {
        // Stopped at its limit, before there is a licensed zip.
        let shop = Shop::over(plugin(""));
        std::fs::write(shop.lab.marks.path().join(STALL), "").unwrap();
        let limits = BuildLimits {
            build: Some(Duration::from_millis(500)),
            step: None,
        };
        let build = Shop::licensed("branch:main").limits(limits);
        let stopped = shop.install(build, &FakeSite::new(&[]), false).await;
        let error = stopped.result.expect_err("stopped");
        assert!(matches!(error, Error::BuildTimedOut { .. }), "{error:?}");
        assert!(stopped.delivered.is_empty());
        assert_nothing_left("stopped");

        // From here on there was one. It installs to another slug:
        let shop = Shop::over(Lab::packaging(&zip_of(&[(
            "other/other.php",
            "<?php\n/* Plugin Name: Other */\n",
        )])));
        let build = Shop::licensed("branch:main");
        let wrong = shop.install(build, &FakeSite::new(&[]), false).await;
        let error = wrong.result.expect_err("another slug");
        assert!(
            matches!(error, Error::Deploy(DeployError::SlugMismatch { .. })),
            "{error:?}"
        );
        assert_eq!(wrong.delivered.len(), 1, "control");
        assert_nothing_left("another slug");

        // Binding it needs a confirmation.
        let shop = Shop::over(plugin(" * Network: true\n"));
        let site = FakeSite::multisite(&[("wp-rocket", "active")]);
        let asks = shop
            .install(Shop::licensed("branch:main"), &site, false)
            .await;
        let error = asks.result.expect_err("a confirmation");
        assert!(
            matches!(
                error,
                Error::Deploy(DeployError::ConfirmationRequired { .. })
            ),
            "{error:?}"
        );
        assert_eq!(asks.delivered.len(), 1, "control");
        assert_nothing_left("a confirmation");

        // The site does not answer any more.
        let shop = Shop::over(plugin(""));
        let site = FakeSite::new(&[]);
        let lost = shop
            .install(Shop::licensed("branch:main"), &site, false)
            .await;
        assert!(!lost.result.expect("a report").report.ok());
        assert_eq!(lost.delivered.len(), 1, "control");
        assert_eq!(site.status("wp-rocket"), "absent");
        assert_nothing_left("an unreachable site");
    });
}
