# Per-session browser computer leased by the browser pool.
# Chromium (headful, on Xvfb) with CDP on 9222 and noVNC on 6080.
# No host mounts and no credentials are baked into this image.
# xdotool (about 0.3 MB with libxdo3) lets the pool run the desktop action
# allow-list (mouse, keyboard) with `docker exec`; it needs no capability and
# writes nothing. Screenshots need no package: Xvfb -fbdir, see entrypoint.sh.
# debian:bookworm-slim publishes linux/amd64 and linux/arm64.
FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive \
    DISPLAY=:0 \
    BROWSER_SCREEN=1280x800x24 \
    BROWSER_USER=browser

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates \
      chromium \
      openbox \
      xvfb \
      x11vnc \
      xdotool \
      novnc \
      websockify \
      fonts-liberation \
      fonts-noto-core \
      fonts-noto-color-emoji \
      libavcodec-extra \
      openssl \
 && find /usr/share/locale -mindepth 1 -maxdepth 1 ! -name 'en*' -exec rm -rf {} + \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt /var/log/apt /var/log/dpkg.log \
      /usr/share/doc /usr/share/man /usr/share/info /usr/share/lintian \
 && useradd --create-home --uid 1000 --shell /bin/bash "${BROWSER_USER}" \
 && mkdir -p /tmp/.X11-unix \
 && chmod 1777 /tmp/.X11-unix

COPY --chmod=0755 entrypoint.sh /usr/local/bin/browser-pool-entrypoint

USER browser
WORKDIR /home/browser

# 9222: Chrome DevTools Protocol (/json/version, websocket).
# 6080: noVNC over HTTP and websocket.
EXPOSE 9222 6080

ENTRYPOINT ["/usr/local/bin/browser-pool-entrypoint"]
