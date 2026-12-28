ARG LIBC=musl
ARG PYTHON_MINOR=3.12

FROM --platform=$BUILDPLATFORM node:24.24.0-alpine3.24 AS builder

ENV NPM_CONFIG_PREFIX=/opt/node-global
ENV PATH=/opt/node-global/bin:$PATH
WORKDIR /tmp/build
COPY package.json .npmrc pnpm-lock.yaml ./
COPY patches/ patches/
RUN npm i -g pnpm@8.3.1 ts-node typescript@5 && \
    pnpm install --prod --frozen-lockfile --ignore-scripts && \
    mkdir -p /scripts/ip2region/data && \
    cp -RL node_modules/undici node_modules/nodemailer /scripts/ && \
    cp -L node_modules/ip2region/data/ip2region.db node_modules/ip2region/data/ipv6wry.db /scripts/ip2region/data/
ARG TARGETARCH
ARG TARGETVARIANT
ARG LIBC
COPY docker/script-modules.cjs ./
RUN node script-modules.cjs /scripts

COPY static/ static/
COPY docker/build-manifest.cjs docker/verify-ui.cjs ./
ARG SOURCE_COMMIT
RUN --network=none node verify-ui.cjs

# Pin amd64 to upstream's musl runtime after native URL parser crashes with APK Node.
FROM --platform=linux/amd64 node:24.24.0-alpine3.24@sha256:0a86784c21bbebb1d901d01fcfb06659da580c0d7e81a712d93e4fa2fb3a89f0 AS node-runtime-amd64

FROM python:${PYTHON_MINOR}-alpine3.24 AS distro-musl
ARG TARGETARCH
ENV QL_USER=root QL_HOME=/root HOME=/root
RUN --mount=type=bind,from=node-runtime-amd64,source=/usr/local/bin/node,target=/tmp/node-runtime-amd64 \
  set -x \
  && apk update -f \
  && apk --no-cache add -f bash \
  coreutils \
  git \
  curl \
  wget \
  tzdata \
  perl \
  openssl \
  nodejs=24.24.0-r0 \
  jq \
  openssh \
  procps \
  netcat-openbsd \
  unzip \
  npm \
  && if [ "$TARGETARCH" = amd64 ]; then \
       cp /tmp/node-runtime-amd64 /usr/local/bin/node; \
       ln -sf /usr/local/bin/node /usr/bin/node; \
     fi \
  && test "$(node --version)" = "v24.24.0" \
  && rm -rf /var/cache/apk/* \
  && ln -sf /usr/share/zoneinfo/Asia/Shanghai /etc/localtime \
  && echo "Asia/Shanghai" > /etc/timezone \
  && git config --global user.email "qinglong@users.noreply.github.com" \
  && git config --global user.name "qinglong" \
  && git config --global http.postBuffer 524288000 \
  && rm -rf /root/.cache \
  && ulimit -c 0

# Download and verify the target Node archive without running under QEMU.
FROM --platform=$BUILDPLATFORM debian:bookworm-slim AS nodebuilder
ARG TARGETARCH
COPY docker/install-node-debian.sh /tmp/install-node-debian.sh
RUN apt-get update && \
  apt-get install --no-install-recommends -y ca-certificates curl xz-utils && \
  sh /tmp/install-node-debian.sh "${TARGETARCH}"

FROM python:${PYTHON_MINOR}-slim-trixie AS distro-glibc
ARG QL_UID=5432
ARG QL_GID=5432
RUN groupadd -g ${QL_GID} qinglong && \
    useradd -m -u ${QL_UID} -g ${QL_GID} -s /bin/bash qinglong && \
    mkdir -p /home/qinglong/bin /home/qinglong/.ssh && \
    chmod 700 /home/qinglong/.ssh && \
    chown -R ${QL_UID}:${QL_GID} /home/qinglong && \
    mkdir -p /etc/sudoers.d && \
    echo 'qinglong ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/qinglong

ENV QL_USER=qinglong
ENV QL_HOME=/home/$QL_USER

COPY --from=nodebuilder /usr/local/bin/node /usr/local/bin/
COPY --from=nodebuilder /usr/local/lib/node_modules/. /usr/local/lib/node_modules/

RUN set -x && \
  ln -s /usr/local/lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm && \
  ln -s /usr/local/lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx && \
  apt-get update && \
  apt-get install --no-install-recommends -y git \
  curl \
  wget \
  tzdata \
  perl \
  openssl \
  openssh-client \
  jq \
  procps \
  netcat-openbsd \
  sudo \
  unzip \
  libatomic1 && \
  apt-get clean && \
  ln -sf /usr/share/zoneinfo/Asia/Shanghai /etc/localtime && \
  echo "Asia/Shanghai" >/etc/timezone && \
  git config --global user.email "qinglong@users.noreply.github.com" && \
  git config --global user.name "qinglong" && \
  git config --global http.postBuffer 524288000 && \
  mkdir /tmp/cron-cli && cd /tmp/cron-cli && \
  apt-get download cron && dpkg-deb -x cron_*.deb payload && \
  install -Dm755 payload/usr/bin/crontab /usr/bin/crontab && \
  install -Dm644 payload/usr/share/doc/cron/copyright /usr/share/doc/cron/copyright && \
  install -d -m700 /var/spool/cron/crontabs && \
  cd / && rm -rf /tmp/cron-cli /var/lib/apt/lists/* /etc/apt/apt.conf.d/docker-clean
ENV HOME=/home/qinglong

FROM distro-${LIBC} AS runtime
ARG TARGETARCH
ARG TARGETVARIANT
ARG PYTHON_MINOR
ENV QL_DIR=/ql
COPY --from=builder /opt/node-global/lib/node_modules/. /usr/local/lib/node_modules/
COPY --from=builder /opt/node-global/bin/. /usr/local/bin/
COPY --from=builder /scripts/ /ql/node_modules/
COPY --from=builder /tmp/build/static/dist/ /ql/static/dist/
RUN --network=none --mount=type=bind,source=docker/compact-ui.py,target=/tmp/compact-ui.py \
    python3 -I /tmp/compact-ui.py /ql/static/dist
# QEMU may advertise ARMv7 when pip selects wheels for the ARMv6 image.
# In particular, the native charset_normalizer modules trap on ARM1176.
RUN --mount=type=tmpfs,target=/tmp/ql-wheels set -eu; \
    if [ "$TARGETARCH/${TARGETVARIANT:-}" = arm/v6 ]; then \
      pip3 download --no-cache-dir --platform any --only-binary=:all: \
        --dest /tmp/ql-wheels requests; \
      pip3 install --ignore-installed --prefix "$QL_DIR/python-base" \
        --no-index --find-links=/tmp/ql-wheels requests; \
      PYTHONPATH="$QL_DIR/python-base/lib/python$PYTHON_MINOR/site-packages" QEMU_CPU=arm1176 python3 -c 'import requests, charset_normalizer.md as md; assert md.__file__.endswith(".py")'; \
    else \
      pip3 install --ignore-installed --prefix "$QL_DIR/python-base" requests; \
    fi

WORKDIR /ql
COPY --chmod=0755 docker/docker-entrypoint.sh docker/
COPY shell/ shell/
COPY docker/runtime/ shell/
COPY sample/ sample/
COPY tsconfig.json version.yaml package.json pnpm-lock.yaml LICENSE ./
COPY --from=rustbin --chmod=0755 /qinglong-server bin/qinglong-server
ARG UPGRADE_VERIFY_KEY
RUN --network=none set -eu; \
    if [ -n "${UPGRADE_VERIFY_KEY:-}" ]; then \
      test "${#UPGRADE_VERIFY_KEY}" = 64; \
      printf '%s' "$UPGRADE_VERIFY_KEY" | grep -Eq '^[0-9a-f]{64}$'; \
      mkdir -p /etc/qinglong; \
      printf '%s\n' "$UPGRADE_VERIFY_KEY" > /etc/qinglong/upgrade-ed25519.pub; \
      chmod 0444 /etc/qinglong/upgrade-ed25519.pub; \
    fi; \
    chmod +x shell/*.sh; ln -s qinglong-server bin/qinglong-runtime-shadow; \
    ln -s /ql/shell/task.sh /usr/local/bin/task; \
    ln -s /ql/shell/update.sh /usr/local/bin/ql; \
    if [ "$QL_USER" != root ]; then chown -R "$QL_USER:$QL_USER" /ql; fi; \
    if [ "$TARGETARCH/$TARGETVARIANT" = arm/v6 ]; then export QEMU_CPU=arm1176; set -- --jitless; fi; \
    test "$(node --version)" = "v24.24.0"; \
    node "$@" shell/node-runtime-probe.cjs; \
    node "$@" -e "require('./sample/notify.js'); require('nodemailer')"; \
    node "$@" -e "const db=new (require('sqlite3').Database)(':memory:'); db.get('SELECT 42 AS answer',(err,row)=>{if(err||row.answer!==42) process.exitCode=1; db.close()})"; \
    test -s static/dist/index.html; command -v crontab; \
    test ! -e static/build; test ! -e back; ! command -v pm2

# No build dependencies in the exported layers. Use the exact same tree
# for the platform archive and the container (including the compressed UI).
FROM scratch AS panel
COPY --from=runtime / /
WORKDIR /ql
ARG SOURCE_COMMIT
ARG PYTHON_MINOR
ARG PYTHON_CACHE=python3.12
ARG PANEL_USER=root
ARG PANEL_HOME=/root
ARG QL_BRANCH=master
LABEL org.opencontainers.image.revision=$SOURCE_COMMIT ql.ui.revision=$SOURCE_COMMIT ql.role=rust ql.python=$PYTHON_MINOR
ENV QL_DIR=/ql QL_BRANCH=$QL_BRANCH QL_CONTAINER=true NODE_ENV=production \
    QL_USER=$PANEL_USER QL_HOME=$PANEL_HOME HOME=$PANEL_HOME LANG=C.UTF-8 SHELL=/bin/bash \
    PNPM_HOME=/ql/data/dep_cache/node PYTHON_HOME=/ql/data/dep_cache/$PYTHON_CACHE \
    PYTHONUSERBASE=/ql/data/dep_cache/$PYTHON_CACHE NODE_PATH=/usr/local/bin:/usr/local/lib/node_modules \
    QL_RUST_PANEL=1 QL_RUST_BIN=/ql/bin/qinglong-server \
    QL_EXPERIMENTAL_SCRIPT_TASK=/usr/local/bin/task
ENV PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:$PNPM_HOME:$PYTHON_HOME/bin:$HOME/bin \
    PIP_CACHE_DIR=$PYTHON_HOME/pip \
    PYTHONPATH=$PYTHON_HOME:$PYTHON_HOME/lib/python$PYTHON_MINOR:$PYTHON_HOME/lib/python$PYTHON_MINOR/site-packages:/ql/python-base/lib/python$PYTHON_MINOR/site-packages
RUN --network=none python3 -c 'import requests' && test -x "$QL_RUST_BIN" && test -x /usr/local/bin/task
VOLUME ["/ql/data"]
EXPOSE 5700
HEALTHCHECK --start-period=15s --start-interval=5s --interval=30s --timeout=2s --retries=3 \
    CMD ["/ql/bin/qinglong-server", "--healthcheck"]
ENTRYPOINT ["/bin/bash", "/ql/docker/docker-entrypoint.sh"]

FROM panel AS pack
ARG TARGETARCH
ARG TARGETVARIANT
ARG SOURCE_COMMIT
COPY --from=builder /tmp/build/node_modules/ /tools/node_modules/
COPY cli/src/internal/maintenance/ /tools/cli/src/internal/maintenance/
COPY docker/build-manifest.cjs /tools/docker/
COPY scripts/build-upgrade-bundle.cjs /tools/scripts/
COPY server/tools/package-platform.cjs /tools/
RUN --network=none set -eu; ulimit -c 0; \
    if [ "$TARGETARCH/$TARGETVARIANT" = arm/v6 ]; then export QEMU_CPU=arm1176; set -- --jitless; fi; \
    QL_BUNDLE_BASE_IMAGE=panel QL_RUST_SOURCE_COMMIT="$SOURCE_COMMIT" node "$@" /tools/package-platform.cjs

FROM scratch AS upgrade
COPY --from=pack /out/ /

FROM panel AS final
