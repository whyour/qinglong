#!/bin/sh
set -eu

# The official Node 24 Bookworm image does not cover s390x. Use the same
# verified upstream release archive on every supported Debian architecture.
version=24.24.0
case "${1:?Missing Docker TARGETARCH}" in
  amd64) arch=x64; checksum=e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17 ;;
  arm64) arch=arm64; checksum=1d72b6c0f94bed300f455af7a57c373b1b899cf6768c51176b336a200db5de31 ;;
  ppc64le) arch=ppc64le; checksum=1b9c39f20f4eaa1c54b2627effd91141c9c069e57dcc395d3bfe57e62d45ef72 ;;
  s390x) arch=s390x; checksum=5051aa0174448b533fb43a470de638111931d9b4e3d136a238070fe3358a0046 ;;
  *) echo "Node ${version} has no supported Debian binary for TARGETARCH=$1" >&2; exit 1 ;;
esac

archive="node-v${version}-linux-${arch}.tar.xz"
curl --fail --location --silent --show-error --retry 3 \
  "https://nodejs.org/dist/v${version}/${archive}" -o "/tmp/${archive}"
printf '%s  %s\n' "${checksum}" "/tmp/${archive}" | sha256sum --check --status
tar -xJf "/tmp/${archive}" -C /usr/local --strip-components=1 --no-same-owner
rm "/tmp/${archive}"
# The target binary is executed and version-checked in the target builder/runtime stages.
test -x /usr/local/bin/node
