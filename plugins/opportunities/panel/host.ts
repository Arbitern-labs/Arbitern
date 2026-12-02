import { connectHost } from "./host-client.mjs";

const host = connectHost("opportunities", "0.1.0");
export const { connected, isConnected } = host;

export function hostRequest(op: "storage.get" | "storage.set" | "watch.add", args: object) {
  return host.hostRequest(op, args);
}
