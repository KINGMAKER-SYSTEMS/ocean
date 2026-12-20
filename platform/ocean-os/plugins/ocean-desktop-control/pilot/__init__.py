"""The pilot: the fast control loop of the desktop assistant.

Standard library only. Runs on /usr/bin/python3 (3.9) and newer.
It reaches the machine only through the `deskd` helper (PROTOCOL.md) and is
driven by clients over its own control socket (PILOT.md).
"""

__version__ = "0.1.0"
