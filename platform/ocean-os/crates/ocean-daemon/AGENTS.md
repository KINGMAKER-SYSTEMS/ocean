# Ocean daemon

- Startup now reconciles unfinished durable agent turns after listener custody is acquired and before intake.
- Session turn projection uses durable request identity and terminal timestamps, exposing interrupted turns as failed with `daemon_restarted` context.
