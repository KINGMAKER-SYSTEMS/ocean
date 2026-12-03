// Private host.rs adapter for Tauri 2's event plugin.
// `ready` reports confirmed subscription, and `dispose` can run immediately.
export function listenNativeEvent(event, handler, readyCommand) {
  const internals = window.__TAURI_INTERNALS__;
  if (typeof internals?.transformCallback !== "function" ||
      typeof internals.unregisterCallback !== "function" ||
      typeof internals.invoke !== "function") {
    throw new Error("Tauri event IPC is unavailable");
  }
  let active = true;
  let eventId;
  const callbackId = internals.transformCallback((raw) => {
    if (active) handler(raw.payload);
  });
  const unlisten = (id) => {
    // Disposal must never throw past the Rust closure's destructor.
    try {
      Promise.resolve(internals.invoke("plugin:event|unlisten", { event, eventId: id }))
        .catch(() => {});
    } catch (_) {}
  };
  const dispose = () => {
    if (!active) return;
    active = false;
    // The callback ID belongs to the webview. The event ID belongs to the plugin.
    internals.unregisterCallback(callbackId);
    if (eventId !== undefined) unlisten(eventId);
  };
  const ready = (async () => {
    try {
      const id = await internals.invoke("plugin:event|listen", {
        event, target: { kind: "Any" }, handler: callbackId,
      });
      if (!Number.isInteger(id) || id < 0 || id > 0xffffffff) {
        throw new Error("Tauri returned an invalid event ID");
      }
      eventId = id;
    } catch (error) {
      dispose();
      console.warn(`Failed to subscribe to native event ${event}`, error);
      return false;
    }
    if (!active) {
      unlisten(eventId);
      return false;
    }
    // The shell may replay queued events as soon as it receives this command.
    if (readyCommand !== undefined) {
      try {
        await internals.invoke(readyCommand);
      } catch (error) {
        console.warn(`Failed to acknowledge native event ${event}`, error);
      }
    }
    return active;
  })();
  return { ready, dispose };
}
