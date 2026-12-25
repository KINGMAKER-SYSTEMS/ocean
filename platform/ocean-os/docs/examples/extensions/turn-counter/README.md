# Turn counter

The smallest extension that does something: a background service in `sh` that
counts the turns Ocean finishes. It asks for no environment variable or secret and
hears of one kind of event, `turn_finished`, which has ids, times and token counts
but nothing that anybody wrote.

| File | What it is |
| --- | --- |
| `ocean-extension.toml` | what the package is, what it runs and what it hears of |
| `counter` | the service; its comments explain the protocol |

Run these in this folder, on the computer where Ocean runs. Installing runs
nothing. Read `counter` before you trust it: like every service, it runs with all
rights of the user who runs Ocean.

```bash
ocean extension install --path .

# Shows what you would allow. The digest is in the answer to the install.
ocean extension trust example.turn-counter --digest sha256:<hex> --ack-native-process counter
# Run it again with --confirm-grant-diff and the confirmation it showed, to allow it.

ocean extension enable example.turn-counter
ocean extension status example.turn-counter     # "healthy" once it runs
```

Let Ocean finish a turn, then look at the count. It is the first number:

```bash
cat ~/.config/ocean-rs/extensions/state/example.turn-counter/data/turns
```

To use a changed copy, or to remove it, switch it off first. A new version has to be
trusted and enabled again.

```bash
ocean extension disable example.turn-counter
ocean extension update example.turn-counter --path .
ocean extension remove example.turn-counter     # keeps the count; --purge-state deletes it
```

What the commands answer is in the
[operator guide](../../../OCEAN_RUNTIME_OPERATOR_GUIDE.md#changing-extensions), and the
protocol is in section 7 of the
[Stage A manifest](../../../specs/2026-07-27-ocean-extension-stage-a-implementation-manifest.md).
The daemon test `extension_startup` installs this folder and takes it through all of
these steps.
