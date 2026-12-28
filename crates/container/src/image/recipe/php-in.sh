# Puts PHP, the tar of php-out.sh on stdin, into the base, and tries it.
set -eu
# Docker's exec has none: files would be open to everybody
umask 022
tar -C /opt -xf -
ln -s /opt/php/bin/php /usr/local/bin/php
printf 'extension=/opt/php/ext/sodium.so\nmemory_limit=-1\n' > /usr/local/etc/php/conf.d/apvm.ini
php -r 'exit(extension_loaded("sodium") ? 0 : 1);'
composer --version
# Its end, for who only sees that the connection ended
echo 'apvm: done' >&2
