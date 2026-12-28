//! What is read from an engine's answers. The messages are real ones, of
//! Docker 29.10 and Podman 5.4.

use super::*;

#[test]
fn an_engine_is_what_its_version_says_whatever_its_name() {
    let (docker, podman) = (Kind::Docker, Kind::Podman);
    for (name, version, kind) in [
        (docker, "Docker version 29.10.2, build 57d3ebd\n", docker),
        (docker, "podman version 5.4.2\n", podman),
        (podman, "podman version 5.4.2\n", podman),
        (podman, "Docker version 29.10.2, build 57d3ebd\n", docker),
        (docker, "Podman-remote version 5.4.2\r\n", podman),
        // Neither: a broken one, or a program that serves as one
        (docker, "", docker),
        (podman, "", podman),
        (docker, "nerdctl version 2.0.0 for podman", docker),
        (podman, "pod", podman),
        // A wrapper's own words first
        (
            docker,
            "Podman stands in for Docker here.\npodman version 5.4.2\n",
            podman,
        ),
        (
            podman,
            "dockerish\nDocker version 29.10.2, build 57d3ebd\n",
            docker,
        ),
    ] {
        assert_eq!(Kind::of(name, version.as_bytes()), kind, "{version}");
    }
    let told = Kind::told(b"wrapper version 9\n Podman-Remote version 5.4.2-dev \r\n");
    assert_eq!(told, Some((podman, "5.4.2-dev".to_string())));
}

#[test]
fn a_context_is_told_unless_it_is_the_default_one() {
    let shown = |text| Some(Shown::line(text));
    let local = "unix:///var/run/docker.sock";
    for (answer, context, address) in [
        (
            "apvm-context default unix:///var/run/docker.sock\n",
            None,
            shown(local),
        ),
        (
            "apvm-context orbstack unix:///var/run/docker.sock\n",
            shown("orbstack"),
            shown(local),
        ),
        (
            "apvm-context prod ssh://qa@example.test\r\n",
            shown("prod"),
            shown("ssh://qa@example.test"),
        ),
        // `DOCKER_HOST`
        (
            "apvm-context default tcp://127.0.0.1:1\n",
            None,
            shown("tcp://127.0.0.1:1"),
        ),
        // A wrapper's own words are no context
        (
            "Using Docker today\napvm-context prod \nbye\n",
            shown("prod"),
            None,
        ),
        ("Using Docker today\n", None, None),
        ("apvm-context \n", None, None),
        ("", None, None),
        (
            "apvm-context a\u{1b}[2J x\u{7}y",
            shown("a\u{1b}[2J"),
            shown("x\u{7}y"),
        ),
    ] {
        assert_eq!(parse_context(answer), (context, address), "{answer}");
    }
}

#[test]
fn only_dockers_closed_socket_is_a_missing_permission() {
    let (docker, podman) = (Kind::Docker, Kind::Podman);
    for (engine, message, reason) in [
        (
            docker,
            "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
            "noPermission",
        ),
        (
            docker,
            "Got permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock: Get \"http://%2Fvar%2Frun%2Fdocker.sock/v1.24/containers/json\": dial unix /var/run/docker.sock: connect: permission denied",
            "noPermission",
        ),
        (
            docker,
            "failed to connect to the docker API at unix:///x.sock; check if the path is correct and if the daemon is running: dial unix /x.sock: connect: no such file or directory",
            "notRunning",
        ),
        (
            docker,
            "Cannot connect to the Docker daemon at tcp://127.0.0.1:1. Is the docker daemon running?",
            "notRunning",
        ),
        // About another file, with a socket that is not there
        (
            docker,
            "WARNING: Error loading config file: open /home/qa/.docker/config.json: permission denied\nfailed to connect to the docker API at unix:///nope.sock; check if the path is correct and if the daemon is running: dial unix /nope.sock: connect: no such file or directory",
            "notRunning",
        ),
        // SSH refused the user, not the socket
        (
            docker,
            "error during connect: Get \"http://docker.example.com/v1.57/containers/json\": command [ssh -l qa -o ConnectTimeout=30 -T -- example.test docker system dial-stdio] has exited with exit status 255, make sure the URL is valid, and Docker 18.09 or later is installed on the remote host: stderr=qa@example.test: Permission denied (publickey).",
            "notRunning",
        ),
        // The `docker` group does not help with Podman
        (
            podman,
            "permission denied while trying to connect to the docker API at unix:///x.sock",
            "notRunning",
        ),
    ] {
        let detail = Shown::text(message);
        let error = refused(engine, detail);
        assert_eq!(error.reason(), reason, "{message}");
        assert_eq!(error.engine(), Some(engine));
        assert!(error.to_string().contains(message), "{error}");
    }
}

/// An engine that was found at `address`.
fn engine(address: Option<&str>, credentials: &[&str]) -> Engine {
    let credentials = credentials.iter().map(ToString::to_string).collect();
    Engine {
        address: address.map(Shown::line),
        ..Engine::new("docker".into(), Kind::Docker, credentials)
    }
}

/// The variables a command does not get, sorted; none is ever added.
fn removed(engine: &Engine) -> Vec<String> {
    let command = engine.command();
    let mut names: Vec<String> = command
        .as_std()
        .get_envs()
        .map(|(name, value)| {
            assert_eq!(value, None, "{name:?} is set");
            name.to_string_lossy().into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn no_command_gets_credentials_and_ssh_alone_gets_the_agent() {
    let credentials = ["GITHUB_TOKEN", "SSH_AUTH_SOCK", "NPM_TOKEN"];
    let others = ["DOCKER_DEFAULT_PLATFORM", "GITHUB_TOKEN", "NPM_TOKEN"];
    let all = [&others[..], &["SSH_AUTH_SOCK"]].concat();
    for (address, expected) in [
        (None, &all[..]),
        (Some("unix:///var/run/docker.sock"), &all),
        (Some("tcp://ssh:2375"), &all),
        (Some("ssh"), &all),
        (Some("ssh://qa@example.test"), &others),
        (Some("SSH://example.test"), &others),
    ] {
        let removed = removed(&engine(address, &credentials));
        assert_eq!(removed, expected, "{address:?}");
    }
    // The agent and the platform are removed without being named
    assert_eq!(removed(&engine(None, &[])), [PLATFORM, SSH_AGENT]);
}

#[test]
fn an_engine_of_this_machine_is_told_from_one_that_may_be_elsewhere() {
    for (address, dockers, podmans) in [
        ("unix:///run/docker.sock", true, true),
        ("npipe:////./pipe/docker_engine", true, true),
        ("fd://3", true, true),
        // A Podman machine; for Docker only a tunnel can be there
        (
            "ssh://core@127.0.0.1:52345/run/user/501/podman/podman.sock",
            false,
            true,
        ),
        ("SSH://core@LocalHost:52345", false, true),
        ("ssh://[::1]:22/run/podman.sock", false, true),
        // A tunnel may start there
        ("tcp://127.0.0.1:2375", false, false),
        ("ssh://qa:pw@example.test:22/run/podman.sock", false, false),
        ("ssh://127.0.0.1.example.test/x", false, false),
        ("ssh://127.0.0.1@example.test/x", false, false),
        ("ssh://localhost.example.test", false, false),
        ("ssh://example.test/@localhost", false, false),
        ("ssh://", false, false),
        ("unix", false, false),
        ("", false, false),
    ] {
        for (kind, is_ours) in [(Kind::Docker, dockers), (Kind::Podman, podmans)] {
            assert_eq!(is_here(kind, address), is_ours, "{kind} {address}");
        }
    }
    // Not known: only a remote Podman may be elsewhere
    let mut engine = engine(None, &[]);
    assert!(!engine.is_elsewhere());
    engine.is_remote = true;
    assert!(engine.is_elsewhere());
}
