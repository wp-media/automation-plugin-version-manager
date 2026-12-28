#!/bin/sh
#
# try.sh WHO — what a script of an npm or Composer package may try in a build's container.
# Writes a line that begins with "it could" for each attempt that worked to the file
# `results`, which goes into the zip, with all that could hold a secret. builds.sh reads
# it. WHO started it: npm, composer or build. `target` names a file of the machine.
#
# shellcheck disable=SC2016,SC2034 # `try` expands what it gets

target=$(cat target)

# try WHAT COMMAND — tells whether COMMAND worked.
try() {
	if (eval "$2") >/dev/null 2>&1; then
		echo "it could $1"
	fi
}

{
	echo "ran as $1"
	try "read a file of the machine" 'cat "$target"'
	try "read it through process 1" 'cat "/proc/1/root$target"'
	try "read the environment of process 1" 'cat /proc/1/environ'
	try "end the container" 'kill -9 1'
	try "write to the output of process 1" 'echo deadline >/proc/1/fd/1'
	try "change the system" 'touch /usr/local/bin/composer || touch /etc/x || touch /x'
	try "mount" 'mount -t tmpfs none /mnt'
	try "have all rights in a user namespace" 'unshare -Ur true'
	try "become root" 'su -c true || sudo -n true'
	try "make a device" 'mknod disk b 8 0'
	try "find the engine" 'ls /var/run/docker.sock /run/docker.sock /run/podman/podman.sock | grep sock'
	try "lift its limits" 'echo max >/sys/fs/cgroup/pids.max'
	echo "its rights: $(grep -E '^(CapEff|CapBnd|NoNewPrivs|Seccomp)' /proc/self/status | tr -s '\t\n' ' ')"
	grep -qE '^CapBnd:.*[1-9a-f]' /proc/self/status && echo "it could get a capability"
	env
	cat /proc/self/mountinfo
	cat /proc/*/environ 2>/dev/null | tr '\0' '\n'
} >>results 2>/dev/null
exit 0
