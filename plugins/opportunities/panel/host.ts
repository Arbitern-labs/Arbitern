import { connectHost } from "../../sdk/panel.mjs";

const host = connectHost("opportunities", "0.1.0");
export const { connected, isConnected, requestSerial: hostRequest } = host;
