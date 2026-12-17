import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

type DeviceInfo = {
  instanceId: string;
  displayName: string;
  platform: string;
};

type DiscoveryStatus =
  { kind: "starting" } | { kind: "running" } | { kind: "failed"; message: string };

export type DiscoverySnapshot = {
  sequence: number;
  localName: string;
  status: DiscoveryStatus;
  peers: DeviceInfo[];
};

export function subscribeDiscovery(
  onSnapshot: (next: DiscoverySnapshot) => void,
  onError: (error: unknown) => void,
): () => void {
  let active = true;
  let unlisten: UnlistenFn | undefined;

  function unsubscribe(): void {
    active = false;
    window.removeEventListener("pagehide", unsubscribe);
    if (unlisten) {
      const stop = unlisten;
      unlisten = undefined;
      void Promise.resolve(stop()).catch((error: unknown) => {
        console.error("取消设备发现订阅失败", error);
      });
    }
  }

  async function connect() {
    try {
      unlisten = await listen<DiscoverySnapshot>("discovery-changed", ({ payload }) => {
        if (active) onSnapshot(payload);
      });
      if (!active) {
        unsubscribe();
        return;
      }

      const snapshot = await invoke<DiscoverySnapshot>("discovery_snapshot");
      if (active) onSnapshot(snapshot);
    } catch (error) {
      if (active) onError(error);
    }
  }

  window.addEventListener("pagehide", unsubscribe);
  void connect();
  return unsubscribe;
}
