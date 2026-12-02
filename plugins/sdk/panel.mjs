// The opaque frame exchanges its fragment nonce for a revocable host port.
export function connectHost(pluginId, version) {
  const nonce = new URLSearchParams(location.hash.slice(1)).get("arbitern");
  const connected = new EventTarget();
  const pending = new Map();
  let port, hostOrigin, appearance;
  let requestId = 0;

  function disconnect() {
    port?.close();
    port = undefined;
    for (const call of pending.values()) call.reject(new Error("工作臺連線已關閉"));
    pending.clear();
  }

  window.addEventListener("message", (event) => {
    if (event.source !== parent || event.data?.protocol !== 1 || !nonce) return;
    if (event.data.type === "arbitern:probe") {
      hostOrigin = event.origin;
      parent.postMessage({ type: "arbitern:hello", nonce }, hostOrigin);
    } else if (event.origin === hostOrigin && event.data.type === "arbitern:connect"
        && event.data.id === pluginId && event.data.version === version && event.ports.length === 1) {
      disconnect();
      const connection = event.ports[0];
      port = connection;
      appearance = { theme: event.data.theme, lang: event.data.lang };
      connection.onmessage = ({ data }) => {
        if (data?.type === "appearance") {
          appearance = { theme: data.theme, lang: data.lang };
          connected.dispatchEvent(new Event("appearance"));
          return;
        }
        const call = pending.get(data?.id);
        if (!call) return;
        pending.delete(data.id);
        if (data.ok) call.resolve(data.result);
        else call.reject(new Error(data.error));
      };
      connection.addEventListener("close", () => { if (port === connection) disconnect(); });
      connection.postMessage({ type: "ack", protocol: 1 });
      connected.dispatchEvent(new Event("ready"));
    }
  });

  window.addEventListener("pagehide", () => {
    port?.postMessage({ type: "bye" });
    disconnect();
  });

  function hostRequest(op, args) {
    return new Promise((resolve, reject) => {
      if (!port) return reject(new Error("工作臺尚未連線"));
      const id = String(++requestId);
      port.postMessage({ type: "request", id, op, args });
      pending.set(id, { resolve, reject });
    });
  }

  // The host accepts one ordinary operation at a time. Candle reads have a
  // separate concurrency limit and use hostRequest directly.
  let queue = Promise.resolve();
  function requestSerial(op, args, signal) {
    const result = queue.then(async () => {
      signal?.throwIfAborted();
      const value = await hostRequest(op, args);
      signal?.throwIfAborted();
      return value;
    });
    queue = result.catch(() => undefined);
    return result;
  }

  return {
    connected,
    get appearance() { return appearance; },
    isConnected: () => Boolean(port),
    hostRequest,
    requestSerial,
  };
}
