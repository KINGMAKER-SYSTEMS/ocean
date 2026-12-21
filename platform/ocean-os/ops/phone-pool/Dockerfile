# Viewer sidecar for one phone-pool session. It joins the phone's (redroid's)
# network namespace and shows the phone through scrcpy on Xvfb, x11vnc on
# loopback and noVNC on 6080, the same watch path as the browser pool.
# No host mounts and no credentials are baked into this image.
# scrcpy is only in trixie-backports (contrib); Debian ships the client only,
# so the matching server is downloaded from the upstream release and checked
# against SCRCPY_SERVER_SHA256, which the build must supply.
FROM debian:trixie-slim

ARG SCRCPY_VERSION=3.3.4
ARG SCRCPY_DEB_VERSION=3.3.4-1~bpo13+1
ARG SCRCPY_SERVER_SHA256=

ENV DEBIAN_FRONTEND=noninteractive \
    DISPLAY=:0 \
    PHONE_SERIAL=127.0.0.1:5555 \
    PHONE_SCREEN=720x1280 \
    SCRCPY_SERVER_PATH=/usr/local/share/scrcpy/scrcpy-server

RUN test -n "${SCRCPY_SERVER_SHA256}" \
 && keyring="$(sed -n 's/^Signed-By: //p' /etc/apt/sources.list.d/debian.sources | head -n 1)" \
 && test -n "${keyring}" \
 && printf '%s\n' "Types: deb" "URIs: http://deb.debian.org/debian" "Suites: trixie-backports" \
      "Components: main contrib" "Signed-By: ${keyring}" > /etc/apt/sources.list.d/backports.sources \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
      adb \
      ca-certificates \
      curl \
      novnc \
      python3 \
      "scrcpy=${SCRCPY_DEB_VERSION}" \
      websockify \
      x11vnc \
      xvfb \
 && mkdir -p /usr/local/share/scrcpy \
 && curl -fsSL -o "${SCRCPY_SERVER_PATH}" \
      "https://github.com/Genymobile/scrcpy/releases/download/v${SCRCPY_VERSION}/scrcpy-server-v${SCRCPY_VERSION}" \
 && echo "${SCRCPY_SERVER_SHA256}  ${SCRCPY_SERVER_PATH}" | sha256sum -c - \
 && apt-get purge -y curl \
 && apt-get autoremove -y \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt /var/log/apt /var/log/dpkg.log \
      /usr/share/doc /usr/share/man /usr/share/info /usr/share/lintian \
 && useradd --create-home --uid 1000 --shell /bin/bash viewer \
 && mkdir -p /tmp/.X11-unix \
 && chmod 1777 /tmp/.X11-unix

COPY --chmod=0755 entrypoint.sh /usr/local/bin/phone-viewer-entrypoint

USER viewer
WORKDIR /home/viewer

# 6080: noVNC over HTTP and websocket (published by the phone container,
# whose network namespace this container shares).
EXPOSE 6080

ENTRYPOINT ["/usr/local/bin/phone-viewer-entrypoint"]
