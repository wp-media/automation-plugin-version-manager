# The base of every build image: what the builds use besides PHP. Runs as root
# in a container of the pinned Alpine image.
set -eu
# Docker's exec has none: files would be open to everybody
umask 022
apk upgrade --no-cache
apk add --no-cache bash ca-certificates curl git nodejs npm patch rsync setpriv tar unzip zip
curl -fsSL -o /usr/local/bin/composer https://getcomposer.org/download/2.11.4/composer.phar
echo "564e8ef1c09f08d3e3244b652e61379ee5153a8ea014debce0490ac9f81ec8de  /usr/local/bin/composer" | sha256sum -c -
chmod 755 /usr/local/bin/composer
adduser -D -H -u 1000 -h /work/home build
mkdir -p /usr/local/etc/php/conf.d
install -d -o build -g build -m 0755 /work
# A filter for every step: no user namespaces. In one of its own a step would
# have all capabilities, and with them more of the kernel to attack; Podman
# lets it make one, Docker does not. It comes on top of the engine's own filter,
# so it only takes away. A program of the kernel's packet filter: each line is
# an instruction, tested in src/run/filter_tests.rs
mkdir -p /usr/local/lib/apvm
{
  printf '\040\000\000\000\004\000\000\000' # 0: the architecture
  printf '\025\000\006\000\267\000\000\300' # 1: arm64: go to its numbers
  printf '\025\000\000\015\076\000\000\300' # 2: x86_64; any other, as 32-bit programs: no such call
  printf '\040\000\000\000\000\000\000\000' # 3: x86_64: the call's number
  printf '\065\000\013\000\000\000\000\100' # 4: x32: no such call
  printf '\025\000\006\000\070\000\000\000' # 5: clone: look at its flags
  printf '\025\000\005\000\020\001\000\000' # 6: unshare: look at its flags
  printf '\025\000\010\006\263\001\000\000' # 7: clone3 hides its flags: no such call, so clone is used; the rest is allowed
  printf '\040\000\000\000\000\000\000\000' # 8: arm64: the call's number
  printf '\025\000\002\000\334\000\000\000' # 9: clone
  printf '\025\000\001\000\141\000\000\000' # 10: unshare
  printf '\025\000\004\002\263\001\000\000' # 11: clone3; the rest is allowed
  printf '\040\000\000\000\020\000\000\000' # 12: the flags
  printf '\105\000\001\000\000\000\000\020' # 13: a new user namespace: not permitted
  printf '\006\000\000\000\000\000\377\177' # 14: allowed
  printf '\006\000\000\000\001\000\005\000' # 15: not permitted (EPERM)
  printf '\006\000\000\000\046\000\005\000' # 16: no such call (ENOSYS)
} >/usr/local/lib/apvm/no-userns.bpf
# Who cannot read a program cannot reach into it while it runs: no other step
# gets hold of this one before the filter is on
chmod 711 "$(command -v setpriv)"
# Its end, for who only sees that the connection ended
echo 'apvm: done' >&2
