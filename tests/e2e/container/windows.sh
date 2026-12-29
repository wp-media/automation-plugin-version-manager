#!/usr/bin/env bash
#
# windows.sh — an engine on GitHub's Windows runners, for the job `windows` of
# .github/workflows/container-pins.yml: Podman's program with its machine, or Docker's
# program (the runner has one) with a Docker in a distribution of WSL2. For Git's bash.
# It installs programs and starts virtual machines, so it wants a throwaway Windows.
#
# Usage: APVM_E2E_CONTAINER=docker|podman windows.sh COMMAND
#   start     Make the engine ready, for the later steps too.
#   logs      Print what helps after a failure.
set -euo pipefail

# shellcheck source=tests/e2e/container/lib.sh
. "$(dirname -- "$0")/lib.sh"

# From its release on GitHub, of 2026-12-28; the machine of Podman 5.8, as the index of
# all systems
PODMAN=5.8.11
PODMAN_SHA256=a88a71df9a02fd1502cac4a251e08a248f8e7a8797b0a0e309e790589aa83422
PODMAN_MACHINE=quay.io/podman/machine-os@sha256:2a3824f94f588b6724c3ef5320aca7dcac41876cfee80fc16c9c9621868fcf02

DISTRIBUTION=Ubuntu-24.04
DOCKER_PORT=2375

# usage — prints this file's header comment.
usage() {
	awk 'NR > 2 && /^#/ { sub(/^# ?/, ""); print; next } NR > 2 { exit }' "$0"
}

# add_unzip — makes an `unzip -q ZIP -d FOLDER` for builds.sh, as Git's bash has none:
# Windows' own tar reads zips.
add_unzip() {
	mkdir -p "$STATE/bin"
	cat >"$STATE/bin/unzip" <<-'SH'
		#!/bin/sh
		exec "$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -xf "$2" -C "$4"
	SH
	chmod +x "$STATE/bin/unzip"
	PATH="$(cygpath -u "$STATE/bin"):$PATH"
	cygpath -w "$STATE/bin" >>"$GITHUB_PATH"
}

# at_most SECONDS COMMAND… — runs a program, and fails if it takes longer: WSL can hang, and
# the job should then still tell what it knows.
at_most() {
	local status=0
	timeout -k 10 "$@" || status=$?
	[ "$status" -lt 124 ] || echo "::warning title=Too slow::more than $1 s: ${*:2:3}" >&2
	return "$status"
}

# in_wsl COMMAND — runs a shell command as root in the distribution, for 5 minutes at most.
in_wsl() {
	# Without it Git's bash turns /… in arguments into paths of Windows
	MSYS_NO_PATHCONV=1 at_most 300 wsl -d "$DISTRIBUTION" -u root -- sh -c "$1"
}

# init_machine — makes Podman's machine, in $LEFT seconds at most.
init_machine() {
	at_most "$LEFT" podman machine init --image "docker://$PODMAN_MACHINE"
}

# start_podman — see the usage.
start_podman() {
	local program folder="$STATE/podman"
	mkdir -p "$folder"
	fetch "https://github.com/containers/podman/releases/download/v$PODMAN/podman-remote-release-windows_amd64.zip" \
		"$PODMAN_SHA256" "$STATE/podman.zip"
	unzip -q "$STATE/podman.zip" -d "$folder"
	program=$(find "$folder" -name podman.exe | head -1)
	[ -n "$program" ] || fail "No Podman" "$(find "$folder" | head -20)"
	PATH="$(cygpath -u "$(dirname "$program")"):$PATH"
	cygpath -w "$(dirname "$program")" >>"$GITHUB_PATH"
	pulled 420 init_machine
	at_most 180 podman machine start --log-level debug
}

# answers_docker HOST:PORT — whether a Docker answers there within some minutes; prints what
# helps if not. Not with `docker`, which waits long for an address that is silent.
answers_docker() {
	within 60 curl -fsS --max-time 3 "http://$1/_ping" || {
		tail -50 "$STATE/dockerd.log"
		in_wsl 'ip address; ip route'
		ipconfig
		curl -sSv --max-time 10 "http://$1/_ping" 2>&1
		return 1
	} >&2
}

# start_docker — see the usage. Its address is the distribution's own: Windows' relay from
# 127.0.0.1 ends a command's output when its input ends (F74 in the plan). There is no TLS:
# only this machine is in that network, and its containers, some of which run code that
# means harm, are kept out by a rule. The machine goes with the job.
start_docker() {
	local address
	at_most 240 wsl --install "$DISTRIBUTION" --no-launch --web-download ||
		at_most 240 wsl --install "$DISTRIBUTION" --no-launch
	# Before Docker is there, which adds addresses of its own
	address=$(in_wsl 'hostname -I' | awk '{ print $1 }')
	[ -n "$address" ] || fail "No address" "WSL's distribution has none"
	address=$address:$DOCKER_PORT
	in_wsl 'uname -a; export DEBIAN_FRONTEND=noninteractive
		apt-get update -qq && apt-get install -y -qq docker.io iptables >/dev/null
		systemctl disable --now docker.service docker.socket 2>/dev/null; true'
	# Containers get to every address of the distribution by this interface. hostile/try.sh
	# tries it
	in_wsl "iptables -I INPUT -i docker0 -p tcp --dport $DOCKER_PORT -j DROP"
	# WSL stops a distribution that nobody uses: this program stays in it
	MSYS_NO_PATHCONV=1 nohup wsl -d "$DISTRIBUTION" -u root -- dockerd \
		-H unix:///var/run/docker.sock -H "tcp://0.0.0.0:$DOCKER_PORT" --tls=false >"$STATE/dockerd.log" 2>&1 </dev/null &
	answers_docker "$address" || fail "No Docker" "the one in WSL does not answer at $address"
	export DOCKER_HOST=tcp://$address
	echo "DOCKER_HOST=$DOCKER_HOST" >>"$GITHUB_ENV"
}

# start — see the usage.
start() {
	mkdir -p "$STATE"
	at_most 60 wsl --version
	add_unzip
	if [ "$ENGINE" = docker ]; then start_docker; else start_podman; fi
	"$ENGINE" version
	"$ENGINE" info
}

# logs — see the usage. Best effort: each part on its own, and never a failure.
logs() {
	set +e
	at_most 60 wsl --list --verbose
	df -h
	"$ENGINE" version
	"$ENGINE" ps -a
	"$ENGINE" image ls -a
	if [ "$ENGINE" = docker ]; then
		tail -100 "$STATE/dockerd.log"
	else
		podman machine list
		podman machine inspect
		podman machine ssh -- journalctl --no-pager -n 100
	fi
	return 0
}

only_throwaway
export WSL_UTF8=1
case "${1:-}" in
start | logs) "$1" ;;
*)
	usage
	exit 2
	;;
esac
