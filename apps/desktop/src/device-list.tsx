import { type JSX, useCallback, useEffect, useRef, useState } from "react";
import { type DiscoverySnapshot, retryDiscovery, subscribeDiscovery } from "@/discovery";

const statusLabels = {
  starting: "启动中",
  running: "运行中",
  failed: "运行失败",
};

export function DeviceList(): JSX.Element {
  const [snapshot, setSnapshot] = useState<DiscoverySnapshot>();
  const [connectionError, setConnectionError] = useState<string>();
  const [retryError, setRetryError] = useState<string>();
  const [retrying, setRetrying] = useState(false);
  const retryPending = useRef(false);

  const acceptSnapshot = useCallback((next: DiscoverySnapshot): void => {
    setSnapshot((current) => (current && current.sequence >= next.sequence ? current : next));
    setConnectionError(undefined);
  }, []);

  useEffect(
    () => subscribeDiscovery(acceptSnapshot, (error) => setConnectionError(String(error))),
    [acceptSnapshot],
  );

  async function handleRetry(): Promise<void> {
    if (retryPending.current) return;
    retryPending.current = true;
    setRetrying(true);
    setRetryError(undefined);
    try {
      acceptSnapshot(await retryDiscovery());
    } catch (error) {
      setRetryError(`无法重试设备发现：${error}`);
    } finally {
      retryPending.current = false;
      setRetrying(false);
    }
  }

  const status = snapshot?.status;
  const peers = snapshot?.peers ?? [];
  const statusLabel = connectionError ? "读取失败" : statusLabels[status?.kind ?? "starting"];
  const errorMessage = connectionError ?? (status?.kind === "failed" ? status.message : undefined);

  return (
    <section className="space-y-6">
      <dl className="grid gap-4 rounded-xl border border-neutral-200 bg-white p-5 sm:grid-cols-2">
        <div>
          <dt className="text-sm text-neutral-600">本机名称</dt>
          <dd className="mt-1 font-medium text-neutral-900">{snapshot?.localName ?? "读取中…"}</dd>
        </div>
        <div>
          <dt className="text-sm text-neutral-600">发现服务</dt>
          <dd className="mt-1 font-medium text-neutral-900" role="status">
            {statusLabel}
          </dd>
        </div>
      </dl>
      {(errorMessage || status?.kind === "failed") && (
        <div className="space-y-3 rounded-lg border border-red-200 bg-red-50 p-4 text-sm text-red-800">
          {errorMessage && (
            <p className="break-words" role="alert">
              {errorMessage}
            </p>
          )}
          {status?.kind === "failed" && (
            <>
              {retryError && (
                <p className="break-words" role="alert">
                  {retryError}
                </p>
              )}
              <button
                className="rounded-md border border-red-300 bg-white px-3 py-1.5 font-medium hover:bg-red-100 focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-red-600 disabled:cursor-not-allowed disabled:opacity-50"
                disabled={retrying}
                onClick={handleRetry}
                type="button"
              >
                重试
              </button>
            </>
          )}
        </div>
      )}
      <section
        className="overflow-hidden rounded-xl border border-neutral-200 bg-white"
        aria-labelledby="online-devices-heading"
      >
        <h2 className="px-5 py-4 font-semibold text-neutral-900" id="online-devices-heading">
          在线设备（{peers.length}）
        </h2>
        {peers.length > 0 && (
          <ul
            className="divide-y divide-neutral-200 border-t border-neutral-200"
            aria-labelledby="online-devices-heading"
          >
            {peers.map((peer) => (
              <li
                className="grid grid-cols-[minmax(0,1fr)_minmax(0,5rem)_auto] items-center gap-4 px-5 py-3 text-sm"
                key={peer.instanceId}
              >
                <strong className="break-words font-medium text-neutral-900">
                  {peer.displayName}
                </strong>
                <span className="break-words text-neutral-600">{peer.platform}</span>
                <span className="text-emerald-700">在线</span>
              </li>
            ))}
          </ul>
        )}
        {peers.length === 0 && status?.kind === "running" && !connectionError && (
          <p className="border-t border-neutral-200 px-5 py-6 text-sm text-neutral-600">
            请在同一局域网的另一台设备上打开 Local First
          </p>
        )}
      </section>
    </section>
  );
}
