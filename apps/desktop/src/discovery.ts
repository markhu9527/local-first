import { invoke } from "@tauri-apps/api/core";

export type Platform = "windows" | "macos" | "linux" | "android" | "ios" | "unknown";

export type DeviceInfo = {
  deviceId: string;
  displayName: string;
  platform: Platform;
};

type DiscoveryFailure =
  | { code: "bind"; port: number }
  | {
      code:
        | "noNetwork"
        | "invalidPort"
        | "socket"
        | "multicast"
        | "worker"
        | "encode"
        | "announce"
        | "readTimeout"
        | "receive";
    };

type DiscoveryStatus =
  | { kind: "starting" }
  | { kind: "running" }
  | { kind: "failed"; reason: DiscoveryFailure; message: string };

export type DiscoverySnapshot = {
  sequence: number;
  localName: string;
  localPlatform: Platform;
  status: DiscoveryStatus;
  peers: DeviceInfo[];
};

export function readDiscovery(): Promise<DiscoverySnapshot> {
  return invoke<DiscoverySnapshot>("discovery_snapshot");
}

export function retryDiscovery(): Promise<DiscoverySnapshot> {
  return invoke<DiscoverySnapshot>("discovery_retry");
}

export function subscribeDiscovery(
  onSnapshot: (next: DiscoverySnapshot) => void,
  onError: (error: unknown) => void,
): () => void {
  let active = true;

  function handleChange(event: Event) {
    onSnapshot((event as CustomEvent<DiscoverySnapshot>).detail);
  }

  window.addEventListener("discovery-changed", handleChange);
  // Let React clean up its first StrictMode effect before it issues a read.
  queueMicrotask(async () => {
    if (!active) return;
    try {
      const snapshot = await readDiscovery();
      if (active) onSnapshot(snapshot);
    } catch (error) {
      if (active) onError(error);
    }
  });

  return () => {
    active = false;
    window.removeEventListener("discovery-changed", handleChange);
  };
}
