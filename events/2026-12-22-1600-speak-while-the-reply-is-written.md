# Spoken replies start with the first sentence

- The Surface app reads each sentence of a reply aloud as soon as it is written,
  instead of waiting for the whole reply. Text that comes before a tool call is
  not read out, unless the turn ends without any other text.
- When a spoken request has no first sentence after four seconds, the app says
  "Working on it." once.
- "Stop", the stop button and mute drop every sentence that is still waiting.
  Starting to talk between two sentences does the same.
- The daemon refuses a speech request of more than 8,000 characters (413) before
  it calls any voice provider.
