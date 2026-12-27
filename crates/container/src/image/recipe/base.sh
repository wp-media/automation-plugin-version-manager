# The base of every build image: what the builds use besides PHP. Runs as root
# in a container of the pinned Alpine image.
set -eu
# Docker's exec has none: files would be open to everybody
umask 022
apk upgrade --no-cache
apk add --no-cache bash ca-certificates curl git nodejs npm patch rsync tar unzip zip
curl -fsSL -o /usr/local/bin/composer https://getcomposer.org/download/2.11.4/composer.phar
echo "564e8ef1c09f08d3e3244b652e61379ee5153a8ea014debce0490ac9f81ec8de  /usr/local/bin/composer" | sha256sum -c -
chmod 755 /usr/local/bin/composer
adduser -D -H -u 1000 -h /work/home build
mkdir -p /usr/local/etc/php/conf.d
install -d -o build -g build -m 0755 /work
