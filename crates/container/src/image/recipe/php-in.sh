# Puts PHP, the tar of php-out.sh on stdin, into the base, and tries it. $1 is
# the size of that tar.
set -eu
# Docker's exec has none: files would be open to everybody
umask 022
cat >/opt/php.tar
# Its end is missing: cut off, as the last word of this script is then
[ "$(wc -c </opt/php.tar)" -eq "$1" ] || exit 0
tar -C /opt -xf /opt/php.tar
rm /opt/php.tar
ln -s /opt/php/bin/php /usr/local/bin/php
printf 'extension=/opt/php/ext/sodium.so\nmemory_limit=-1\n' > /usr/local/etc/php/conf.d/apvm.ini
php -r 'exit(extension_loaded("sodium") ? 0 : 1);'
composer --version
# Its end, for who only sees that the connection ended
echo 'apvm: done' >&2
