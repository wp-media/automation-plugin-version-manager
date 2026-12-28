//! What the container gets beside the libraries. Fetching itself is tested in
//! `git::private`, whole builds in `build::container::tests`.

use apvm_container::shown::Shown;
use tempfile::TempDir;

use super::*;

/// Two, of which one's name starts as the other's.
const LIBRARIES: &[PrivateLibrary] = &[
    PrivateLibrary {
        package: "inpsyde/lib",
        repo: "apvm-stand-in/lib",
    },
    PrivateLibrary {
        package: "inpsyde/lib-more",
        repo: "apvm-stand-in/lib-more",
    },
];

/// The address that git with [`git_config`] uses for `address`.
fn rewritten(address: &str) -> String {
    let home = TempDir::new().unwrap();
    let config = home.path().join(".gitconfig");
    std::fs::write(&config, git_config(LIBRARIES)).unwrap();
    let out = crate::git::command()
        .args(["ls-remote", "--get-url", address])
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(home.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn every_address_of_a_library_leads_to_its_copy() {
    for host in [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ] {
        for name in ["lib", "lib-more"] {
            let address = format!("{host}apvm-stand-in/{name}.git");
            let copy = format!("/work/private/{name}.git");
            assert_eq!(rewritten(&address), copy, "{address}");
        }
    }
}

#[test]
fn other_addresses_stay_as_they_are() {
    for address in [
        "https://github.com/apvm-stand-in/other.git",
        // Its name starts with a library's
        "https://github.com/apvm-stand-in/lib-other.git",
        "git@github.com:apvm-stand-in/lib-other.git",
        "https://github.com/other/lib.git",
        "https://example.test/apvm-stand-in/lib.git",
        "git@example.test:apvm-stand-in/lib.git",
    ] {
        assert_eq!(rewritten(address), address);
    }
}

#[test]
fn the_error_names_the_plugin_the_repository_and_what_to_do() {
    let text = |error| not_fetched("p", "a/lib", &error).to_string();
    let no_access = "Build error: p needs the private repository a/lib, which apvm's GitHub token \
                     cannot read: use a token that can";
    assert_eq!(text(FetchError::NoAccess(None)), no_access);
    let said = Shown::text("remote: Repository not found.");
    assert_eq!(
        text(FetchError::NoAccess(Some(said))),
        format!("{no_access}\nremote: Repository not found.")
    );
    assert_eq!(
        text(FetchError::Failed(Shown::text("Could not resolve host"))),
        "Build error: p needs the private repository a/lib, which could not be fetched: Could not \
         resolve host"
    );
}

#[test]
fn a_file_that_cannot_be_written_is_named() {
    let folder = TempDir::new().unwrap();
    std::fs::write(folder.path().join("home"), "a file").unwrap();
    let file = folder.path().join("home/.gitconfig");
    let error = write(&file, "").unwrap_err().to_string();
    assert!(error.contains("Failed to write"), "{error}");
}

/// The workspace of an ordinary build can be read by all users of a system.
#[cfg(unix)]
#[tokio::test]
async fn only_the_owner_can_read_them() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = TempDir::new().unwrap();
    let everybody = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(workspace.path(), everybody).unwrap();
    let folder = prepare(&[], &[], "p", false, None, workspace.path()).await;
    let folder = folder.unwrap();
    assert_eq!(folder.path().parent(), Some(workspace.path()));
    let mode = folder.path().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}
