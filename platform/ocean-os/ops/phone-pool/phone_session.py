#!/usr/bin/env python3
"""The session document the pool returns for ``kind: "phone"``.

A pure function, shaped like the browser pool's ``session_document`` so the
daemon and Surface treat both kinds the same way: noVNC links with the
passwords in the URL fragment (browsers never send it to a server),
``view_only`` explicit, and ``path`` set when the links go through the
session gateway. There is no adb endpoint in it: adbd's port is never
published at all. Agents act through ``actions_url`` and nothing else.
"""

from __future__ import annotations

import ipaddress
import re

import phone_actions as actions
from phone_actions import PoolError
from pool_service import SESSION_ID_PATTERN, format_utc

VNC_PASSWORD_PATTERN = re.compile(r"[A-Za-z0-9]{8}")
CAPABILITY_PATTERN = re.compile(r"[A-Za-z0-9_-]{16,128}")


def _url_host(host):
    """An IP literal or ``localhost`` ready for a URL authority; anything else is refused."""
    if host != "localhost":
        try:
            ipaddress.ip_address(host.strip("[]") if isinstance(host, str) else host)
        except ValueError:
            raise PoolError(500, "invalid_advertise_host", "advertise host must be an IP address or localhost") from None
    return f"[{host}]" if ":" in host and not host.startswith("[") else host


def phone_session_document(container, expires_at, advertise_host, screen, gateway=None):
    """The 201/200 body for a phone lease.

    ``container`` is the ``PhoneContainer`` from ``PhoneRuntime.create``: it
    carries the session id, the noVNC loopback port and the (control,
    view-only) VNC passwords the runtime delivered to x11vnc.
    ``expires_at`` is epoch seconds. ``screen`` is the device-reported
    ``{"width", "height"}`` plus the boot ``dpi``. ``gateway`` is
    ``(port, vnc_capability)`` when the session gateway fronts the box.
    """
    session_id, vnc_port = container.session_id, container.vnc_port
    if not isinstance(session_id, str) or not SESSION_ID_PATTERN.fullmatch(session_id):
        raise PoolError(400, "invalid_session", "session id is malformed")
    control, view = container.vnc_passwords
    if not all(isinstance(p, str) and VNC_PASSWORD_PATTERN.fullmatch(p) for p in (control, view)) or control == view:
        raise PoolError(500, "invalid_vnc_passwords", "VNC passwords must be two distinct 8-character alphanumerics")
    host = _url_host(advertise_host)
    if gateway is None:
        if type(vnc_port) is not int or not 0 < vnc_port < 65536:
            raise PoolError(500, "invalid_port", "noVNC port is not a TCP port")
        novnc = f"http://{host}:{vnc_port}/vnc.html#autoconnect=1&resize=scale"
    else:
        gateway_port, capability = gateway
        if type(gateway_port) is not int or not isinstance(capability, str) or not CAPABILITY_PATTERN.fullmatch(capability):
            raise PoolError(500, "invalid_gateway", "gateway port or capability is malformed")
        prefix = f"p/{session_id}/{capability}/vnc"
        novnc = f"http://{host}:{gateway_port}/{prefix}/vnc.html#autoconnect=1&resize=scale&path={prefix}/websockify"
    return {
        "kind": "phone",
        "session_id": session_id,
        "vnc_url": f"{novnc}&view_only=0&password={control}",
        "vnc_view_url": f"{novnc}&view_only=1&password={view}",
        "expires_at": format_utc(expires_at),
        "screen": {"width": int(screen["width"]), "height": int(screen["height"]), "dpi": int(screen["dpi"])},
        "actions_url": f"/sessions/{session_id}/phone",
        "actions": list(actions.ACTIONS),
    }
