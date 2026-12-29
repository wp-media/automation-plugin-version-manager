#!/usr/bin/env bash
#
# macos.sh — an engine on GitHub's Intel Macs, for the job `macos` of
# .github/workflows/container-pins.yml: Colima with Docker's program, or Podman and its
# machine. Works with macOS' bash 3.2. It installs programs and starts a virtual machine,
# so it wants a throwaway Mac: elsewhere than in GitHub Actions APVM_E2E_THROWAWAY=1.
#
# Usage: APVM_E2E_CONTAINER=docker|podman macos.sh COMMAND
#   start     Download the programs, each of a fixed version with its checksum, and start
#             the engine.
#   test      Run crates/container/tests/run_e2e.rs.
#   logs      Print what helps after a failure.
set -euo pipefail

# shellcheck source=tests/e2e/container/lib.sh
. "$(dirname -- "$0")/lib.sh"

# The first three from their releases on GitHub, Docker's program from
# https://download.docker.com/mac/static/stable/x86_64/, of 2026-12-28. Podman 6 has no
# program for Intel Macs. Colima checks the image of its machine itself, by a checksum
# that is in the program.
COLIMA=0.10.3
COLIMA_SHA256=3082737fe8a98afda11cba7d9a20b6e56fe80c6153464beda04bec630758770b
LIMA=2.3.2
LIMA_SHA256=ee8fdd7001c04ae27056b212cef451a5453fa9533858a2d74773dc8a179f9f6f
PODMAN=5.8.11
PODMAN_SHA256=a564e3ebb73dba10ae581781a02c3eec1b0c52bcd22b87051e9a3e68a65de308
DOCKER=29.10.2
DOCKER_SHA256=9c6e016313cca6e838e902a8506e3da2aed0ebcbe0f1d40ca483e65e5523a14d
# The machine of Podman 5.8, as the index of all systems
PODMAN_MACHINE=quay.io/podman/machine-os@sha256:2a3824f94f588b6724c3ef5320aca7dcac41876cfee80fc16c9c9621868fcf02

# What the machine gets. A build needs 1.6 GB of memory (F12), and 4 GiB are its limit;
# GitHub's Mac has 14 GB and 4 processors.
CPUS=4
MEMORY_GIB=6
DISK_GIB=30

# usage — prints this file's header comment.
usage() {
	awk 'NR > 2 && /^#/ { sub(/^# ?/, ""); print; next } NR > 2 { exit }' "$0"
}

# start_colima — see the usage.
start_colima() {
	local github=https://github.com
	fetch "$github/abiosoft/colima/releases/download/v$COLIMA/colima-Darwin-x86_64" \
		"$COLIMA_SHA256" "$STATE/colima"
	fetch "$github/lima-vm/lima/releases/download/v$LIMA/lima-$LIMA-Darwin-x86_64.tar.gz" \
		"$LIMA_SHA256" "$STATE/lima.tar.gz"
	fetch "https://download.docker.com/mac/static/stable/x86_64/docker-$DOCKER.tgz" \
		"$DOCKER_SHA256" "$STATE/docker.tgz"
	sudo mkdir -p /usr/local/bin
	sudo tar -xzf "$STATE/lima.tar.gz" -C /usr/local
	sudo tar -xzf "$STATE/docker.tgz" -C /usr/local/bin --strip-components 1 docker/docker
	sudo install -m 0755 "$STATE/colima" /usr/local/bin/colima
	# No folder of the Mac in the machine: apvm needs none
	colima start --runtime docker --vm-type vz --cpu "$CPUS" --memory "$MEMORY_GIB" \
		--disk "$DISK_GIB" --mount none --verbose
	docker context ls
}

# start_podman — see the usage.
start_podman() {
	fetch "https://github.com/containers/podman/releases/download/v$PODMAN/podman-installer-macos-amd64.pkg" \
		"$PODMAN_SHA256" "$STATE/podman.pkg"
	sudo installer -pkg "$STATE/podman.pkg" -target /
	export PATH="/opt/podman/bin:$PATH"
	[ -z "${GITHUB_PATH:-}" ] || echo /opt/podman/bin >>"$GITHUB_PATH"
	# 8 of the step's 20 minutes: a try that begins at their end still has time
	pulled 480 podman machine init --image "docker://$PODMAN_MACHINE" --cpus "$CPUS" \
		--memory $((MEMORY_GIB * 1024)) --disk-size "$DISK_GIB"
	podman machine start
	podman machine inspect
}

# start — see the usage.
start() {
	mkdir -p "$STATE"
	sysctl -n hw.model hw.memsize hw.ncpu kern.hv_support
	df -h "$STATE"
	if [ "$ENGINE" = docker ]; then start_colima; else start_podman; fi
	"$ENGINE" version
	"$ENGINE" info
}

# logs — see the usage. Best effort: each part on its own, and never a failure.
logs() {
	set +e
	df -h
	"$ENGINE" version
	"$ENGINE" ps -a
	"$ENGINE" image ls -a
	if [ "$ENGINE" = docker ]; then
		colima status --verbose
		tail -100 "$HOME"/.colima/_lima/colima/*.log
	else
		podman machine list
		# Of a pull that the step's limit stopped, nothing was printed
		tail -5 "$STATE/pulled.log"
		podman machine ssh -- journalctl --no-pager -n 100
	fi
	return 0
}

only_throwaway
case "${1:-}" in
start | logs) "$1" ;;
test) run_tests -p apvm-container --test run_e2e ;;
*)
	usage
	exit 2
	;;
esac
