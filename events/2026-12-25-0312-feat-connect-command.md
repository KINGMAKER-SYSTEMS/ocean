time:      [03:12] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/connect-command
type:      [feature-request]
area:      [frontend]

`/connect` in the terminal lets a phone or laptop use Ocean. It shows the name that turning phone access on makes public and asks first, waits for the certificate, draws a QR code beside the address and the code in text, asks for the number on the device and what the device may do, and gives it a name. `/devices` lists the devices, lets one send or stops it, removes one, and turns access off for all. A key answers a question only when the whole question is on the screen and the keyboard rested since it came up, so a paste, a held key or typing meant for the chat says nothing. The daemon got `GET /v1/devices/access`, which tells the name without changing anything, and `code_ends_at`, by which a window sees that its code is over; its refusals now have sentences. Requests with the owner's key share one function that sends it only to this computer. `/beam` opens `/connect` unless `OCEAN_SURFACE_URL` names a published web proxy: its link worked only on the computer itself. Checked with a stub daemon through every step, and with the real program in terminals of 80 by 24, 80 by 50 and 160 by 50. No real phone and no real Tailscale was used.
_________________________________________________________________________________
