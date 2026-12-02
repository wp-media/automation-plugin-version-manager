# syntax=docker/dockerfile:1.27.1@sha256:4edf897a3ffa55b89f906fc8cc78afdb3f1834cc9c7083565e611a8a7d5fe99e
#
# APVM QA mirror: one container shaped like the shared QA site (plan §3.7, P13.1):
# Ubuntu 24.04, nginx, PHP-FPM 8.5 for the web, PHP 8.3 for WP-CLI, MySQL 8.0 on the
# local socket, OpenSSH and sudo, a WordPress site owned by www-data with 0777 modes.
# Provisioning: apvm-qa.sh. Plugins and themes: plugins.lock. Layout: ../README.md.
#
# Pinned: the base image and the Dockerfile frontend by digest, the PHP PPA key by
# fingerprint, WP-CLI by SHA-512, WordPress and plugins by SHA-256 (plugins.lock), the
# helper plugin by a digest of its files. APT package versions are not pinned (see below).

# Ubuntu 24.04 (noble), multi-arch index digest of 2026-11-30.
ARG UBUNTU_IMAGE=ubuntu:24.04@sha256:562111b88caa79c71391c0c4d3c2114a7d5c35915c20561fd893cb1e07929e6b

FROM ${UBUNTU_IMAGE}

# ppa:ondrej/php signing key, as Launchpad publishes it (signing_key_fingerprint).
ARG PHP_PPA_FINGERPRINT=B8DC7E53946656EFBCE4C1DD71DAEAAB4AD4CAB6
# Same WP-CLI pin as ../target/Dockerfile (self-test.sh checks it). Read by
# `apvm-qa wp-cli` and `apvm-qa check-pins`: keep each ARG on one `ARG NAME=value` line.
ARG WP_CLI_VERSION=2.12.0
ARG WP_CLI_SHA512=be928f6b8ca1e8dfb9d2f4b75a13aa4aee0896f8a9a0a1c45cd5d2c98605e6172e6d014dda2e27f88c98befc16c040cbb2bd1bfa121510ea5cdf5f6a30fe8832

SHELL ["/bin/bash", "-o", "pipefail", "-c"]
ENV DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8

# The PPA as a deb822 source whose key must carry the pinned fingerprint (no
# add-apt-repository, which trusts whatever key Launchpad serves).
RUN printf 'Acquire::Retries "5";\n' >/etc/apt/apt.conf.d/80-apvm-qa-retries \
 && apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gnupg \
 && install -d -m 0755 /etc/apt/keyrings \
 && curl -fsSL --retry 5 --retry-all-errors -o /etc/apt/keyrings/ondrej-php.asc \
      "https://keyserver.ubuntu.com/pks/lookup?op=get&options=mr&search=0x${PHP_PPA_FINGERPRINT}" \
 && export GNUPGHOME="$(mktemp -d)" \
 && keys=$(gpg --show-keys --with-colons /etc/apt/keyrings/ondrej-php.asc) \
 && rm -rf "$GNUPGHOME" \
 && if [ "$(awk -F: '$1 == "pub"' <<<"$keys" | wc -l)" -ne 1 ] \
      || [ "$(awk -F: '$1 == "fpr" { print $10; exit }' <<<"$keys")" != "$PHP_PPA_FINGERPRINT" ]; then \
      echo "ppa:ondrej/php key does not match fingerprint $PHP_PPA_FINGERPRINT" >&2; exit 1; \
    fi \
 && printf '%s\n' 'Types: deb' 'URIs: https://ppa.launchpadcontent.net/ondrej/php/ubuntu' \
      'Suites: noble' 'Components: main' 'Signed-By: /etc/apt/keyrings/ondrej-php.asc' \
      >/etc/apt/sources.list.d/ondrej-php.sources \
 && rm -rf /var/lib/apt/lists/*

# QA's packages (plan §3.7). Not version-pinned: Ubuntu and the PPA drop superseded
# builds, and no PPA snapshot service is verified; the base digest pins the release and
# P13.3's facts check fails on a major.minor drift. The host keys openssh-server's
# postinst generates are deleted in this same layer, so none ship in the image.
# hadolint ignore=DL3008
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      nginx openssh-server sudo mysql-server-8.0 git unzip zip rsync curl ca-certificates \
      php8.5-{cli,common,bcmath,curl,gd,igbinary,imagick,imap,intl,ldap,mbstring,mysql,pgsql,readline,redis,soap,sqlite3,xml,xsl,zip} \
      php8.3-{cli,common,bcmath,curl,gd,igbinary,imagick,imap,intl,ldap,mbstring,mysql,pgsql,readline,redis,soap,sqlite3,xml,xsl,zip} \
      php8.5-fpm php8.3-opcache \
 && update-alternatives --set php /usr/bin/php8.3 \
 && rm -rf /var/lib/apt/lists/* /etc/ssh/ssh_host_*

# WP-CLI through apvm-qa's pinned fetch (a mismatch prints both digests). Copied here,
# not with the other files below, because this step needs it.
COPY --chmod=0755 apvm-qa.sh /usr/local/bin/apvm-qa
RUN apvm-qa wp-cli

# The site root (one variable on the host: APVM_E2E_QA_SITE_PATH, see ../lib/common.sh).
ARG QA_SITE_PATH=/var/www/html/qa-site
# backwpup-helper's public repository (its Plugin URI). Empty: the helper is left out.
ARG BACKWPUP_HELPER_REPO=
ENV APVM_E2E_QA_SITE_PATH=${QA_SITE_PATH}

COPY --chmod=0440 sudoers /etc/sudoers.d/apvm-qa
COPY --chmod=0644 sshd_config /etc/ssh/sshd_config.d/apvm-qa.conf
COPY --chmod=0644 nginx-site.conf /etc/nginx/sites-available/apvm-qa
COPY --chmod=0644 www.conf /etc/php/8.5/fpm/pool.d/www.conf
COPY --chmod=0644 90-opcache-custom.ini 99-custom.ini /etc/php/8.5/fpm/conf.d/
COPY --chmod=0644 plugins.lock /usr/local/share/apvm-qa/plugins.lock
COPY --chmod=0644 .local/plugins.lock /usr/local/share/apvm-qa/plugins.local.lock
COPY --chmod=0755 entrypoint.sh /usr/local/bin/apvm-qa-entrypoint

# Validate the configs, then provision the login user and the site files (downloads
# happen here, so container starts and resets are offline). Host keys are generated
# per container at start, never baked into the image.
RUN visudo -cf /etc/sudoers.d/apvm-qa \
 && ssh-keygen -A && install -d -m 0755 /run/sshd && sshd -t && rm -f /etc/ssh/ssh_host_* \
 && php-fpm8.5 -t \
 && apvm-qa image \
 && nginx -t

EXPOSE 22 80

HEALTHCHECK --interval=10s --timeout=5s --start-period=180s --start-interval=1s --retries=3 \
  CMD ["apvm-qa", "health"]

ENTRYPOINT ["apvm-qa-entrypoint"]
