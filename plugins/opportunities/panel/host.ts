const nonce = new URLSearchParams(location.hash.slice(1)).get("arbitern");
let port: MessagePort | undefined;
let requestId = 0;
type Pending = { resolve: (value: unknown) => void; reject: (error: Error) => void };
const pending = new Map<string, Pending>();
export const connected = new EventTarget();

function disconnect() {
  port?.close();
  port = undefined;
  for (const call of pending.values()) call.reject(new Error("工作臺連線已關閉"));
  pending.clear();
}

let hostOrigin: string | undefined;
window.addEventListener("message", (event) => {
  if (event.source !== parent || event.data?.protocol !== 1 || !nonce) return;
  if (event.data.type === "arbitern:probe") {
    hostOrigin = event.origin;
    parent.postMessage({ type: "arbitern:hello", nonce }, hostOrigin);
  } else if (event.origin === hostOrigin && event.data.type === "arbitern:connect"
      && event.data.id === "opportunities" && event.data.version === "0.1.0" && event.ports.length === 1) {
    disconnect();
    const connection = event.ports[0];
    port = connection;
    connection.onmessage = ({ data }) => {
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

export const isConnected = () => Boolean(port);

export function hostRequest(op: "storage.get" | "storage.set" | "watch.add", args: object) {
  return new Promise<unknown>((resolve, reject) => {
    if (!port) return reject(new Error("工作臺尚未連線"));
    const id = String(++requestId);
    port.postMessage({ type: "request", id, op, args });
    pending.set(id, { resolve, reject });
  });
}
