export function connectHost(pluginId: string, version: string): {
  connected: EventTarget;
  readonly appearance: { theme: "dark" | "light"; lang: "en" | "zh-Hans" } | undefined;
  isConnected: () => boolean;
  hostRequest: (op: string, args: object) => Promise<unknown>;
};
