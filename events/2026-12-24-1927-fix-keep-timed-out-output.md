# A voice test no longer loses its closed port to another test

- worktree: fix/keep-timed-out-output
- date: 2026-12-24
- time: 19:27 UTC
- agent: Claude Opus 5.6
- type: gh-actions
- area: ocean-os ocean-daemon tests/voice_speech
- validation: the voice tests of `ocean-daemon` on macOS and Linux, and the two changed tests 30 more times on Linux. A server put on the freed port gave the old test the error of the build; with the new test that server gets "address in use"

The build of this branch failed in `voice_stt_falls_back_to_openai_on_xai_5xx_and_transport_error`, which has nothing to do with the bash tool. The test needs an address that refuses connections. It opened a listener, closed it, and used its port. Tests run at the same time, so another one could get that port and answer with 404, and Ocean rightly does not try the second provider after a 404. The test now keeps a socket that has the port but does not listen. Such a socket refuses connections, and nobody else can get its port. `openai_connection_refused_is_transport_with_fallback` had the same mistake and is corrected too.
