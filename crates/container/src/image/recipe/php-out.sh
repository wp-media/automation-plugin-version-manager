# Takes PHP out of its pinned official image, with its own libraries and
# loader, so that an old PHP runs on a newer Alpine. A tar on stdout; what the
# programs say goes to stderr.
set -eu
# Docker's exec has none: files would be open to everybody
umask 022
exec 3>&1 1>&2
apk add --no-cache patchelf
mkdir -p /opt/php/bin /opt/php/lib /opt/php/ext
cp /usr/local/bin/php /opt/php/bin/php
cp "$(php -r 'echo ini_get("extension_dir");')"/sodium.so /opt/php/ext/
# musl's ldd takes one file at a time
for b in /opt/php/bin/php /opt/php/ext/sodium.so; do ldd "$b" 2>/dev/null; done | awk '$2=="=>"{print $3}' | sort -u | while read -r l; do cp -L "$l" /opt/php/lib/; done
ld=$(ls /lib/ld-musl-*.so.1); cp -L "$ld" /opt/php/lib/
patchelf --set-interpreter "/opt/php/lib/${ld##*/}" --set-rpath /opt/php/lib /opt/php/bin/php
patchelf --set-rpath /opt/php/lib /opt/php/ext/sodium.so
for l in /opt/php/lib/*.so*; do case $l in */ld-musl*|*/libc.musl*) ;; *) patchelf --set-rpath /opt/php/lib "$l";; esac; done
# The connection may lose the end of the tar, and tar takes one that ends between
# two files for whole: so its size is told, on the other stream
size=$(tar -C /opt -cf - php | wc -c)
tar -C /opt -cf - php >&3
echo "apvm: $size bytes" >&2
# Its end, for who only sees that the connection ended
echo 'apvm: done' >&2
