import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createSocket } from "node:dgram";
import { once } from "node:events";
import { access, mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";
import { isDeepStrictEqual, promisify } from "node:util";

// Run from the repository root with pnpm dev, a Debug app, and the Core --lib test binary.
const executable = resolve("target/debug/local-first.exe");
const loopback = "127.0.0.1";
const group = "239.255.42.99";
const discoveryPort = "LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT";
const faultDirectory = "LOCAL_FIRST_DISCOVERY_FAULT_DIR";
const devUrl = `http://${loopback}:1420`;
const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu;
const exec = promisify(execFile);
const windowsOptions = { windowsHide: true, timeout: 5000 };
const decoder = new TextDecoder("utf-8", { fatal: true });

async function until(probe, description, timeout = 12_000) {
  const deadline = performance.now() + timeout;
  do {
    const result = await probe();
    if (result) return result;
    await sleep(35);
  } while (performance.now() < deadline);
  throw new Error(`timeout: ${description}`);
}

async function freeDebugPort() {
  const server = createServer();
  server.listen(0, loopback);
  await once(server, "listening", { signal: AbortSignal.timeout(3000) });
  const { port } = server.address();
  server.close();
  await once(server, "close", { signal: AbortSignal.timeout(3000) });
  return port;
}

function launch(file, args, env, stdin = "ignore") {
  const child = spawn(file, args, {
    env: { ...process.env, ...env },
    stdio: [stdin, "pipe", "pipe"],
    windowsHide: true,
  });
  const proc = { child, stderr: "" };
  child.on("error", (error) => {
    proc.error = error;
  });
  child.stderr.setEncoding("utf8").on("data", (chunk) => {
    proc.stderr = (proc.stderr + chunk).slice(-4000);
  });
  return proc;
}

function exited({ child }) {
  return child.exitCode !== null || child.signalCode !== null;
}

function requireRunning(proc, label) {
  if (proc.error) throw proc.error;
  assert.ok(proc.child.pid && !exited(proc), `${label} exited: ${proc.stderr}`);
}

async function stopProcess(proc, label, stop) {
  if (!proc?.child.pid || exited(proc)) return;
  try {
    await stop();
    await until(() => exited(proc), `${label} exit`, 4000);
    assert.equal(proc.child.exitCode, 0, `${label} exit: ${proc.stderr}`);
  } finally {
    if (!exited(proc)) {
      proc.child.kill();
      await until(() => exited(proc), `${label} termination`, 4000);
    }
  }
}

async function attach(app, debugPort) {
  const target = await until(async () => {
    requireRunning(app, "A");
    const response = await fetch(`http://${loopback}:${debugPort}/json/list`, {
      signal: AbortSignal.timeout(800),
    }).catch(() => undefined);
    if (response?.ok) {
      return (await response.json()).find((tab) => tab.type === "page" && tab.webSocketDebuggerUrl);
    }
  }, "WebView2 DevTools endpoint");
  const url = new URL(target.webSocketDebuggerUrl);
  assert.equal(url.hostname, loopback);
  assert.equal(Number(url.port), debugPort);

  const socket = new WebSocket(url);
  try {
    await once(socket, "open", { signal: AbortSignal.timeout(3000) });
  } catch (error) {
    socket.close();
    throw error;
  }
  const pending = new Map();
  let nextId = 0;
  socket.addEventListener("message", ({ data }) => {
    const { id, result, error } = JSON.parse(data);
    const request = pending.get(id);
    if (!request) return;
    clearTimeout(request.timer);
    pending.delete(id);
    if (error) request.reject(new Error(error.message));
    else request.resolve(result);
  });
  function command(method, params = {}) {
    assert.equal(socket.readyState, WebSocket.OPEN, `CDP disconnected before ${method}`);
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`CDP timeout on ${method}`));
      }, 5000);
      pending.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  return {
    command,
    attachedUrl: target.url,
    async evaluate(expression) {
      const result = await command("Runtime.evaluate", {
        expression,
        awaitPromise: true,
        returnByValue: true,
      });
      if (result.exceptionDetails) {
        throw new Error(
          result.exceptionDetails.exception?.description ?? result.exceptionDetails.text,
        );
      }
      return result.result.value;
    },
    close: () => socket.close(),
  };
}

async function netstat(protocol) {
  const { stdout } = await exec("netstat.exe", ["-ano", "-p", protocol], windowsOptions);
  return stdout.split(/\r?\n/u).map((line) => line.trim().split(/\s+/u));
}

async function assertDesktopAndLoopback(pid, debugPort) {
  const { stdout } = await exec(
    "powershell.exe",
    [
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      `(Get-Process -Id ${pid} -ErrorAction Stop).MainWindowTitle`,
    ],
    windowsOptions,
  );
  const title = stdout.trim();
  assert.equal(title, "Local First");
  const listeners = (await netstat("tcp")).filter(
    (parts) => parts[3] === "LISTENING" && parts[1].endsWith(`:${debugPort}`),
  );
  assert.deepEqual(
    listeners.map((parts) => parts[1]),
    [`${loopback}:${debugPort}`],
  );
  console.log("native window and DevTools", { pid, title, endpoint: listeners[0][1] });
}

function udpEndpoints(entries, pid, port) {
  return entries.filter(
    (parts) => parts[0] === "UDP" && parts[1].endsWith(`:${port}`) && parts[3] === String(pid),
  );
}

async function assertSingleEndpoint(pid, port) {
  const endpoints = udpEndpoints(await netstat("udp"), pid, port);
  assert.equal(endpoints.length, 1, `A UDP endpoints at ${port}`);
  console.log("A UDP endpoint", { pid, endpoint: endpoints[0][1] });
}

function launchPeer(peerExe, port) {
  const proc = launch(
    peerExe,
    ["--exact", "discovery::loopback_tests::peer_child", "--ignored", "--nocapture"],
    {
      [discoveryPort]: String(port),
      [faultDirectory]: undefined,
    },
    "pipe",
  );
  const messages = [];
  const prefix = "DISCOVERY_TEST ";
  const lines = createInterface({ input: proc.child.stdout });
  lines.on("line", (line) => {
    if (line.startsWith(prefix)) messages.push(line.slice(prefix.length));
  });
  proc.child.stdin.on("error", (error) => {
    proc.error = error;
  });
  return {
    ...proc,
    send: (command) => {
      requireRunning(proc, "B");
      proc.child.stdin.write(`${command}\n`);
    },
    waitFor: (kind, timeout = 5000) =>
      until(
        () => {
          requireRunning(proc, "B");
          const failure = messages.find((line) => line.startsWith("FAILED "));
          assert.equal(failure, undefined);
          const index = messages.findIndex((line) => line.startsWith(`${kind} `));
          if (index >= 0) return messages.splice(index, 1)[0].slice(kind.length + 1);
        },
        `B ${kind}`,
        timeout,
      ),
  };
}

async function bind(socket, address) {
  socket.bind(0, address);
  await once(socket, "listening", { signal: AbortSignal.timeout(3000) });
  return socket.address().port;
}

function recordAnnouncements(observer, port) {
  const packets = [];
  observer.on("message", (bytes, source) => {
    const receivedAt = performance.now();
    if (source.address !== loopback || source.port !== port || bytes.length > 256) return;
    try {
      const wire = decoder.decode(bytes);
      const { version, type, instanceId, displayName, platform } = JSON.parse(wire);
      if (
        version === 1 &&
        type === "announce" &&
        uuid.test(instanceId) &&
        typeof displayName === "string" &&
        typeof platform === "string"
      ) {
        packets.push({ receivedAt, wire, device: { instanceId, displayName, platform } });
      }
    } catch {
      // The receiver also ignores invalid datagrams.
    }
  });
  return packets;
}

// CDP installs this before React. The Tauri event probe also sees stale native IDs even
// when no JS callback for them exists in this document.
function installProbe(gateResponses) {
  if (window !== window.top) return;
  const event = "discovery-changed";
  const requests = [];
  const dispatchIds = [];
  const windowDispatches = [];
  const windowListenerChanges = [];
  const windowListeners = new Map();
  const appCallbacks = [];
  const gates = new Map();
  const errors = [];
  let gateNextRetry = false;
  const nativeFetch = window.fetch.bind(window);
  window.__internal_unstable_listeners_object_id__ ??= Object.create(null);
  const listeners = window.__internal_unstable_listeners_object_id__;
  listeners[event] = new Proxy(Object.create(null), {
    get(target, key, receiver) {
      if (typeof key === "string" && /^\d+$/u.test(key)) dispatchIds.push(Number(key));
      return Reflect.get(target, key, receiver);
    },
  });

  const add = window.addEventListener;
  const remove = window.removeEventListener;
  const dispatch = window.dispatchEvent;
  window.addEventListener = function (type, listener, options) {
    if (this === window && type === event && typeof listener === "function") {
      const id = `window:${windowListenerChanges.length + 1}`;
      const wrapped = (message) => {
        listener.call(window, message);
        appCallbacks.push({
          id,
          payload: structuredClone(message.detail),
          handledAt: performance.now(),
        });
      };
      windowListeners.set(listener, { id, wrapped });
      windowListenerChanges.push({ action: "add", id, at: performance.now() });
      return add.call(this, type, wrapped, options);
    }
    return add.call(this, type, listener, options);
  };
  window.removeEventListener = function (type, listener, options) {
    const registered = this === window && type === event && windowListeners.get(listener);
    if (registered) {
      windowListeners.delete(listener);
      windowListenerChanges.push({ action: "remove", id: registered.id, at: performance.now() });
      return remove.call(this, type, registered.wrapped, options);
    }
    return remove.call(this, type, listener, options);
  };
  window.dispatchEvent = function (message) {
    if (this === window && message.type === event) {
      windowDispatches.push(structuredClone(message.detail));
    }
    return dispatch.call(this, message);
  };

  window.__discoverySyncProbe = {
    read: () => ({
      timeOrigin: performance.timeOrigin,
      requests,
      dispatchIds,
      windowDispatches,
      windowListenerChanges,
      appCallbacks,
      errors,
      activeIds: [
        ...requests
          .filter(
            ({ command, handlerId, result }) =>
              command === "listen" &&
              Number.isInteger(result) &&
              window.__TAURI_INTERNALS__.callbacks.has(handlerId),
          )
          .map(({ result }) => result),
        ...Array.from(windowListeners.values(), ({ id }) => id),
      ],
    }),
    release(index) {
      const release = gates.get(index);
      if (!release) throw new Error(`no response held for request ${index}`);
      return release();
    },
    holdNextRetry() {
      if (gateNextRetry) throw new Error("already holding the next discovery_retry");
      gateNextRetry = true;
    },
    clearDispatchIds() {
      dispatchIds.length = 0;
    },
  };

  function watchCallback(id, observe) {
    const callbacks = window.__TAURI_INTERNALS__.callbacks;
    const callback = callbacks.get(id);
    if (!callback) {
      errors.push(`missing Tauri callback ${id}`);
      return;
    }
    callbacks.set(id, (value) => {
      const result = callback(value);
      observe(value);
      return result;
    });
  }

  window.fetch = async (input, init) => {
    if (typeof input !== "string" || init?.method !== "POST") return nativeFetch(input, init);
    const url = new URL(input, location.href);
    if (url.hostname !== "ipc.localhost" && url.protocol !== "ipc:")
      return nativeFetch(input, init);
    const command = decodeURIComponent(url.pathname.slice(1));
    const isSnapshot = command === "discovery_snapshot";
    const isRetry = command === "discovery_retry";
    const isListen = command === "plugin:event|listen";
    if (!isSnapshot && !isRetry && !isListen && command !== "plugin:event|unlisten")
      return nativeFetch(input, init);
    const args = JSON.parse(init.body);
    if (!isSnapshot && !isRetry && args.event !== event) return nativeFetch(input, init);
    const holdRetry = isRetry && gateNextRetry;
    if (holdRetry) gateNextRetry = false;

    const record = {
      index: requests.length,
      command: isRetry ? "retry" : isSnapshot ? "snapshot" : isListen ? "listen" : "unlisten",
      requestedAt: performance.now(),
      args: isRetry ? args : undefined,
      eventId: args.eventId,
      handlerId: args.handler,
    };
    requests.push(record);
    if (isListen) {
      watchCallback(args.handler, ({ id, payload }) => {
        appCallbacks.push({ id, payload: structuredClone(payload), handledAt: performance.now() });
      });
    } else if (isSnapshot || isRetry) {
      const callbackId = Number(new Headers(init.headers).get("Tauri-Callback"));
      watchCallback(callbackId, () => {
        record.callbackAt = performance.now();
      });
    }

    const response = await nativeFetch(input, init);
    try {
      const body = await response.clone().text();
      record.result = body ? JSON.parse(body) : null;
      record.receivedAt = performance.now();
      if (response.headers.get("Tauri-Response") !== "ok") errors.push(`${command}: ${body}`);
    } catch (error) {
      errors.push(`${command}: ${error}`);
    }
    if (holdRetry || (gateResponses && (isListen || isSnapshot))) {
      await new Promise((resolve) => {
        const release = () => {
          clearTimeout(timer);
          gates.delete(record.index);
          record.releasedAt = performance.now();
          resolve();
          return record.releasedAt;
        };
        const timer = setTimeout(() => {
          errors.push(`gate expired for ${command} request ${record.index}`);
          release();
        }, 15_000);
        gates.set(record.index, release);
      });
    }
    return response;
  };
}

function inspectUi() {
  const name = [...document.querySelectorAll("dt")].find(
    (label) => label.textContent.trim() === "本机名称",
  )?.nextElementSibling;
  const status = document.querySelector('[role="status"]');
  const alert = document.querySelector('[role="alert"]');
  const heading = document.getElementById("online-devices-heading");
  const visible = (node) =>
    !!node?.getClientRects().length && getComputedStyle(node).visibility === "visible";
  const emptyHint = heading?.parentElement.querySelector("p");
  const retry = [...document.querySelectorAll("button")].find(
    (button) => button.textContent.trim() === "重试",
  );
  return {
    timeOrigin: performance.timeOrigin,
    name: name?.textContent.trim(),
    nameVisible: visible(name),
    status: status?.textContent.trim(),
    statusVisible: visible(status),
    alert: alert?.textContent.trim(),
    alertVisible: visible(alert),
    emptyHint: visible(emptyHint) && emptyHint.textContent.trim(),
    retryVisible: visible(retry),
    retryDisabled: retry?.disabled ?? false,
    count: heading?.textContent.trim(),
    countVisible: visible(heading),
    rows: [...document.querySelectorAll('ul[aria-labelledby="online-devices-heading"] > li')].map(
      (row) => ({
        visible: [...row.children].every(visible),
        values: [...row.children].map((cell) => cell.textContent.trim()),
      }),
    ),
  };
}

const readUi = (cdp) => cdp.evaluate(`(${inspectUi.toString()})()`);
const uiRows = (peers) =>
  peers.map(({ displayName, platform }) => ({
    visible: true,
    values: [displayName, platform, "在线"],
  }));
const readSnapshot = (cdp) =>
  cdp.evaluate("window.__TAURI_INTERNALS__.invoke('discovery_snapshot')");
const twoFrames = (cdp) =>
  cdp.evaluate("new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))");

async function readProbe(cdp) {
  const probe = await cdp.evaluate("window.__discoverySyncProbe?.read()");
  if (probe) assert.deepEqual(probe.errors, [], "Tauri IPC probe errors");
  return probe;
}

const requestsFor = (probe, command) =>
  probe.requests.filter((request) => request.command === command);

async function reload(cdp, oldTimeOrigin) {
  await cdp.command("Page.reload");
  return until(async () => {
    const probe = await readProbe(cdp);
    return probe && probe.timeOrigin !== oldTimeOrigin && probe.timeOrigin;
  }, "new document with IPC probe");
}

async function rendered(cdp, timeOrigin, peers, status = "运行中") {
  const rows = uiRows(peers);
  return until(async () => {
    const page = await readUi(cdp);
    if (
      page.timeOrigin !== timeOrigin ||
      page.status !== status ||
      !isDeepStrictEqual(page.rows, rows)
    )
      return;
    assert.equal(page.count, `在线设备（${peers.length}）`);
    assert.ok(page.nameVisible && page.statusVisible && page.countVisible);
    return page;
  }, `rendered ${status} with ${peers.length} peer(s)`);
}

function assertWindowListener(probe) {
  assert.deepEqual(requestsFor(probe, "listen"), []);
  assert.deepEqual(requestsFor(probe, "unlisten"), []);
  assert.deepEqual(
    probe.windowListenerChanges.map(({ action }) => action),
    ["add", "remove", "add"],
  );
  const [first, removed, current] = probe.windowListenerChanges;
  assert.equal(removed.id, first.id);
  assert.notEqual(first.id, current.id);
  assert.deepEqual(probe.activeIds, [current.id]);
  return current;
}

function assertDispatch(probe, listenerId, snapshot, beforeWindowDispatches = 0) {
  const tauriEvent = typeof listenerId === "number";
  assert.deepEqual(
    probe.dispatchIds,
    tauriEvent ? [listenerId] : [],
    "native discovery listener ids",
  );
  assert.deepEqual(
    probe.windowDispatches.slice(beforeWindowDispatches),
    tauriEvent ? [] : [snapshot],
  );
}

async function holdStartup(cdp, previousTimeOrigin) {
  const timeOrigin = await reload(cdp, previousTimeOrigin);
  const probe = await until(async () => {
    const probe = await readProbe(cdp);
    const listens = requestsFor(probe, "listen");
    if (listens.length) {
      return (
        listens.length >= 2 && listens.every(({ receivedAt }) => receivedAt !== undefined) && probe
      );
    }
    return requestsFor(probe, "snapshot")[0]?.receivedAt !== undefined && probe;
  }, "native startup IPC response held");
  const listens = requestsFor(probe, "listen");
  const reads = requestsFor(probe, "snapshot");
  assert.equal(probe.timeOrigin, timeOrigin);
  if (listens.length) {
    assert.equal(listens.length, 2);
    assert.notEqual(listens[0].result, listens[1].result);
    assert.equal(reads.length, 0);
    assert.deepEqual(requestsFor(probe, "unlisten"), []);
    assert.deepEqual(
      probe.activeIds,
      listens.map(({ result }) => result),
    );
    assert.ok(listens.every(({ releasedAt }) => releasedAt === undefined));
  } else {
    const current = assertWindowListener(probe);
    assert.equal(reads.length, 1);
    assert.ok(current.at <= reads[0].requestedAt);
    assert.equal(reads[0].callbackAt, undefined);
    assert.equal(reads[0].releasedAt, undefined);
  }
  return probe;
}

async function assertSubscriptionOrderAndLateSnapshot(cdp, initialPage, peer, instanceId, packets) {
  const { identifier } = await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(true)`,
  });
  const abandoned = await holdStartup(cdp, initialPage.timeOrigin);
  console.log("startup responses held before reload", JSON.stringify(abandoned));
  // Keep the first document's native responses gated while a real reload destroys it.
  const held = await holdStartup(cdp, abandoned.timeOrigin);
  const { timeOrigin } = held;
  const [first, current] = requestsFor(held, "listen");
  const release = (record) => cdp.evaluate(`window.__discoverySyncProbe.release(${record.index})`);
  let listenerId;
  let listenerReadyAt;
  if (first) {
    await release(first);
    const cancelled = await until(async () => {
      const probe = await readProbe(cdp);
      return (
        requestsFor(probe, "unlisten").some(({ receivedAt }) => receivedAt !== undefined) && probe
      );
    }, "StrictMode unlisten for the late first registration");
    assert.deepEqual(
      requestsFor(cancelled, "unlisten").map(({ eventId }) => eventId),
      [first.result],
    );
    assert.deepEqual(cancelled.activeIds, [current.result]);
    assert.deepEqual(requestsFor(cancelled, "snapshot"), []);
    listenerId = current.result;
    listenerReadyAt = await release(current);
  } else {
    const listener = assertWindowListener(held);
    listenerId = listener.id;
    listenerReadyAt = listener.at;
  }
  await cdp.evaluate("window.__discoverySyncProbe.clearDispatchIds()");
  const oldRead = await until(
    async () =>
      requestsFor(await readProbe(cdp), "snapshot").find(
        ({ receivedAt }) => receivedAt !== undefined,
      ),
    "native initial snapshot response held",
  );
  const old = oldRead.result;
  assert.ok(listenerReadyAt <= oldRead.requestedAt);
  assert.equal(old.status.kind, "running");
  assert.equal(old.localName, initialPage.name);
  assert.deepEqual(old.peers, []);

  peer.send("GO");
  const running = await peer.waitFor("RUNNING");
  const { device: peerB } = await until(
    () => packets.find(({ device }) => device.instanceId === instanceId),
    "B first UDP announcement",
  );
  assert.equal(peerB.platform, "Windows");
  const pageBeforeOldRead = await rendered(cdp, timeOrigin, [peerB]);
  const beforeOldRead = await readProbe(cdp);
  const joined = { ...old, sequence: old.sequence + 1, peers: [peerB] };
  assert.deepEqual(
    beforeOldRead.appCallbacks.map(({ id, payload }) => ({ id, payload })),
    [{ id: listenerId, payload: joined }],
  );
  assert.equal(requestsFor(beforeOldRead, "snapshot")[0].callbackAt, undefined);
  const oldReleasedAt = await release(oldRead);
  assert.ok(beforeOldRead.appCallbacks[0].handledAt < oldReleasedAt);
  const delivered = await until(
    async () =>
      requestsFor(await readProbe(cdp), "snapshot").find(
        ({ callbackAt }) => callbackAt !== undefined,
      ),
    "actual delivery of old snapshot callback",
  );
  assert.ok(delivered.callbackAt >= oldReleasedAt);
  await twoFrames(cdp);
  const pageAfterOldRead = await readUi(cdp);
  assert.deepEqual(pageAfterOldRead, pageBeforeOldRead);
  assert.equal(pageAfterOldRead.count, "在线设备（1）");
  assert.deepEqual(pageAfterOldRead.rows, uiRows([peerB]));
  const complete = await readProbe(cdp);
  assert.equal(requestsFor(complete, "snapshot").length, 1);
  assert.deepEqual(
    requestsFor(complete, "unlisten").map(({ eventId }) => eventId),
    first ? [first.result] : [],
  );
  await cdp.command("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  console.log(
    "subscription order and late snapshot",
    JSON.stringify({
      timeOrigin,
      listenerReadyAt,
      windowListenerChanges: complete.windowListenerChanges,
      tauriListenRequests: requestsFor(complete, "listen"),
      tauriUnlistenRequests: requestsFor(complete, "unlisten"),
      activeIds: complete.activeIds,
      snapshotRequest: delivered,
      appCallbacks: complete.appCallbacks,
      oldReleasedAt,
      running,
      nativeDispatchIds: complete.dispatchIds,
      windowDispatches: complete.windowDispatches,
      pageAfterOldRead,
    }),
  );
  assertDispatch(complete, listenerId, joined);
  return { joined, peerB, timeOrigin };
}

async function assertReloadKeepsOneListener(cdp, joined, previousTimeOrigin) {
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  let timeOrigin = previousTimeOrigin;
  let currentListenId;
  for (let round = 1; round <= 3; round += 1) {
    timeOrigin = await reload(cdp, timeOrigin);
    const page = await rendered(cdp, timeOrigin, joined.peers);
    const probe = await until(async () => {
      const current = await readProbe(cdp);
      return (
        (current.windowListenerChanges.length > 0 ||
          requestsFor(current, "unlisten").some(({ receivedAt }) => receivedAt !== undefined)) &&
        current
      );
    }, `round ${round} StrictMode unlisten completed`);
    const listens = requestsFor(probe, "listen");
    const reads = requestsFor(probe, "snapshot");
    const unlistens = requestsFor(probe, "unlisten");
    assert.equal(probe.timeOrigin, timeOrigin);
    assert.equal(probe.appCallbacks.length, 0);
    assert.equal(reads.length, 1);
    assert.deepEqual(reads[0].result, joined);
    if (listens.length) {
      assert.equal(listens.length, 2);
      assert.deepEqual(
        unlistens.map(({ eventId }) => eventId),
        [listens[0].result],
      );
      assert.deepEqual(probe.activeIds, [listens[1].result]);
    } else {
      assert.ok(assertWindowListener(probe).at <= reads[0].requestedAt);
    }
    assert.equal(page.name, joined.localName);
    [currentListenId] = probe.activeIds;
    console.log(
      "reload",
      JSON.stringify({
        round,
        timeOrigin,
        currentListenId,
        cancelledId: unlistens[0]?.eventId ?? probe.windowListenerChanges[1].id,
        nativeListenRequests: listens.length,
        snapshot: reads[0].result,
        eventCallbacks: probe.appCallbacks.length,
        page,
      }),
    );
  }
  return { timeOrigin, currentListenId };
}

function assertCadence(packets, peer) {
  const times = packets
    .filter(({ device }) => device.instanceId === peer.instanceId)
    .map(({ receivedAt }) => receivedAt);
  const intervals = times.slice(1).map((time, index) => time - times[index]);
  console.log("UDP cadence", JSON.stringify({ peer, times, intervals }));
  assert.ok(times.length >= 4, "at least four announcements");
  assert.ok(
    intervals.every((gap) => gap >= 2500 && gap <= 4000),
    `three second cadence: ${intervals}`,
  );
}

async function assertQuietHeartbeats(cdp, peer, peerA, peerB, joined, packets) {
  // B starts after A's first announcement and may need A's next heartbeat.
  await peer.waitFor("FOUND");
  peer.send("SNAPSHOT");
  const peerSnapshot = JSON.parse(await peer.waitFor("SNAPSHOT"));
  assert.equal(peerSnapshot.localName, peerB.displayName);
  assert.equal(peerSnapshot.status.kind, "running");
  assert.deepEqual(peerSnapshot.peers, [peerA]);
  console.log("B snapshot", JSON.stringify(peerSnapshot));

  const beforeSnapshot = await readSnapshot(cdp);
  assert.deepEqual(beforeSnapshot, joined);
  const beforePage = await readUi(cdp);
  assert.equal(beforePage.count, "在线设备（1）");
  await cdp.evaluate("window.__discoverySyncProbe.clearDispatchIds()");
  const before = await readProbe(cdp);

  // Count IPC from before the first measured periodic packet so handling that packet is included.
  const observeAfter = performance.now();
  const observed = await until(
    async () => {
      assert.deepEqual(await readUi(cdp), beforePage);
      const window = packets.filter(({ receivedAt }) => receivedAt >= observeAfter);
      const fromB = window.filter(({ device }) => device.instanceId === peerB.instanceId);
      if (fromB.length < 4) return;
      const duration = fromB.at(-1).receivedAt - fromB[0].receivedAt;
      if (duration >= 9000) return { duration, fromB };
    },
    "at least 9 seconds of periodic B announcements",
    20_000,
  );
  await twoFrames(cdp);
  const after = await readProbe(cdp);
  const counts = {
    nativeDispatchLookups: after.dispatchIds.length - before.dispatchIds.length,
    windowDispatches: after.windowDispatches.length - before.windowDispatches.length,
    appEventCallbacks: after.appCallbacks.length - before.appCallbacks.length,
    snapshotRequests:
      requestsFor(after, "snapshot").length - requestsFor(before, "snapshot").length,
  };
  const afterSnapshot = await readSnapshot(cdp);
  const afterPage = await readUi(cdp);
  console.log(
    "quiet heartbeats",
    JSON.stringify({
      windowDurationMs: observed.duration,
      peerBPacketTimes: observed.fromB.map(({ receivedAt }) => receivedAt),
      counts,
      beforeSnapshot,
      afterSnapshot,
      page: afterPage,
    }),
  );
  assert.ok(observed.duration >= 9000);
  assert.ok(
    observed.fromB.length >= 4 &&
      observed.fromB.every(({ wire }) => wire === observed.fromB[0].wire),
  );
  assert.deepEqual(counts, {
    nativeDispatchLookups: 0,
    windowDispatches: 0,
    appEventCallbacks: 0,
    snapshotRequests: 0,
  });
  assert.deepEqual(afterSnapshot, beforeSnapshot);
  assert.deepEqual(afterPage, beforePage);
  assert.deepEqual(
    new Set(packets.map(({ device }) => device.instanceId)),
    new Set([peerA.instanceId, peerB.instanceId]),
  );
  assertCadence(packets, peerA);
  assertCadence(packets, peerB);
}

async function send(sender, port, message) {
  await new Promise((resolve, reject) => {
    const signal = AbortSignal.timeout(3000);
    signal.addEventListener("abort", () => reject(signal.reason), { once: true });
    sender.send(JSON.stringify({ version: 1, ...message }), port, group, (error) => {
      if (error) reject(error);
      else resolve();
    });
  });
}

async function assertFullSnapshotsForVisibleChanges(
  cdp,
  sender,
  port,
  baseline,
  { timeOrigin, currentListenId },
) {
  const peerB = baseline.peers[0];
  const added = {
    instanceId: "550e8400-e29b-41d4-a716-446655440002",
    displayName: "T04 Peer",
    platform: "Windows",
  };
  const renamed = { ...added, displayName: "T04 Renamed" };
  const changedPlatform = { ...renamed, platform: "macOS" };
  const stages = [
    { label: "join", message: { type: "announce", ...added }, peers: [peerB, added] },
    { label: "rename", message: { type: "announce", ...renamed }, peers: [peerB, renamed] },
    {
      label: "platform",
      message: { type: "announce", ...changedPlatform },
      peers: [peerB, changedPlatform],
    },
    {
      label: "goodbye",
      message: { type: "goodbye", instanceId: added.instanceId },
      peers: [peerB],
    },
  ];
  let snapshot;
  for (const [index, { label, message, peers }] of stages.entries()) {
    await cdp.evaluate("window.__discoverySyncProbe.clearDispatchIds()");
    const before = await readProbe(cdp);
    await send(sender, port, message);
    await rendered(cdp, timeOrigin, peers);
    await twoFrames(cdp);
    const page = await readUi(cdp);
    const after = await readProbe(cdp);
    const appCallbacks = after.appCallbacks.slice(before.appCallbacks.length);
    snapshot = appCallbacks[0]?.payload;
    console.log(
      "visible change",
      JSON.stringify({
        label,
        currentListenId,
        nativeDispatchIds: after.dispatchIds,
        windowDispatches: after.windowDispatches.length - before.windowDispatches.length,
        appCallbacks,
        snapshot,
        page,
      }),
    );
    assertDispatch(after, currentListenId, snapshot, before.windowDispatches.length);
    assert.deepEqual(
      appCallbacks.map(({ id }) => id),
      [currentListenId],
    );
    assert.deepEqual(snapshot, {
      sequence: baseline.sequence + index + 1,
      localName: baseline.localName,
      status: { kind: "running" },
      peers,
    });
    assert.equal(requestsFor(after, "snapshot").length, requestsFor(before, "snapshot").length);
    assert.equal(page.timeOrigin, timeOrigin);
    assert.equal(page.count, `在线设备（${peers.length}）`);
    assert.deepEqual(page.rows, uiRows(peers));
  }
  return snapshot;
}

async function assertStatusSnapshotRenders(cdp, snapshot, timeOrigin) {
  const message = "T04 状态测试";
  const failed = {
    ...snapshot,
    sequence: snapshot.sequence + 1,
    status: { kind: "failed", message },
  };
  await cdp.evaluate(
    `window.dispatchEvent(new CustomEvent('discovery-changed', { detail: ${JSON.stringify(failed)} }))`,
  );
  const page = await rendered(cdp, timeOrigin, snapshot.peers, "运行失败");
  assert.equal(page.alert, message);
  assert.equal(page.alertVisible, true);
  assert.equal(page.name, snapshot.localName);
  assert.equal(page.count, "在线设备（1）");
  console.log("injected status snapshot rendered", JSON.stringify({ failed, page }));
}

function assertHealthyEmpty(page, snapshot) {
  assert.deepEqual(snapshot.status, { kind: "running" });
  assert.deepEqual(snapshot.peers, []);
  assert.equal(page.status, "运行中");
  assert.equal(page.count, "在线设备（0）");
  assert.equal(page.emptyHint, "请在同一局域网的另一台设备上打开 Local First");
  assert.equal(page.alertVisible, false);
  assert.equal(page.retryVisible, false);
}

function assertFailedPage(page, message, disabled = false) {
  assert.equal(page.status, "运行失败");
  assert.equal(page.alertVisible, true);
  assert.equal(page.alert, message);
  assert.equal(page.emptyHint, false);
  assert.equal(page.retryVisible, true, "重试按钮可见");
  assert.equal(page.retryDisabled, disabled);
}

async function holdRetry(cdp, clicks) {
  const before = await readProbe(cdp);
  const count = requestsFor(before, "retry").length;
  await cdp.evaluate(`(() => {
    const button = [...document.querySelectorAll('button')].find(
      (button) => button.textContent.trim() === '重试'
    );
    if (!button || button.disabled) throw new Error('retry button is not enabled');
    window.__discoverySyncProbe.holdNextRetry();
    for (let index = 0; index < ${clicks}; index += 1) button.click();
  })()`);
  const after = await until(async () => {
    const probe = await readProbe(cdp);
    return requestsFor(probe, "retry")[count]?.receivedAt !== undefined && probe;
  }, "native discovery_retry response held");
  const requests = requestsFor(after, "retry");
  assert.equal(requests.length, count + 1, `${clicks} button click(s) send one request`);
  const held = requests[count];
  assert.deepEqual(held.args, {});
  assert.equal(held.releasedAt, undefined);
  assert.equal(held.callbackAt, undefined);
  return { before, held };
}

async function releaseRetry(cdp, held) {
  const releasedAt = await cdp.evaluate(`window.__discoverySyncProbe.release(${held.index})`);
  const delivered = await until(async () => {
    const request = (await readProbe(cdp)).requests[held.index];
    return request.callbackAt !== undefined && request;
  }, "actual delivery of discovery_retry callback");
  assert.equal(delivered.releasedAt, releasedAt);
  assert.ok(delivered.callbackAt >= releasedAt);
  await twoFrames(cdp);
  return delivered;
}

function assertRetryEvents(before, after, snapshots) {
  assert.deepEqual(after.windowDispatches.slice(before.windowDispatches.length), snapshots);
  assert.deepEqual(
    after.appCallbacks.slice(before.appCallbacks.length).map(({ payload }) => payload),
    snapshots,
  );
}

function nextStarting(failed) {
  return { ...failed, sequence: failed.sequence + 1, status: { kind: "starting" }, peers: [] };
}

async function assertRetryEndpoints({ app, peer, port }, a, stage) {
  const entries = await netstat("udp");
  const aPid = app.child.pid;
  const bPid = peer.child.pid;
  const counts = {
    a: udpEndpoints(entries, aPid, port).length,
    b: udpEndpoints(entries, bPid, port).length,
  };
  assert.deepEqual(counts, { a, b: 1 });
  console.log("T05 UDP endpoints", JSON.stringify({ stage, port, aPid, bPid, counts }));
}

async function assertFaultPersists(fixture, fault, firstFailed, timeOrigin) {
  const { cdp } = fixture;
  const { before, held } = await holdRetry(cdp, 1);
  const after = await until(async () => {
    const probe = await readProbe(cdp);
    return probe.windowDispatches.length >= before.windowDispatches.length + 2 && probe;
  }, "retry publishes Starting and Failed");
  const starting = nextStarting(firstFailed);
  const failed = { ...firstFailed, sequence: firstFailed.sequence + 2, peers: [] };
  assertRetryEvents(before, after, [starting, failed]);
  if (fault === "send") {
    assert.ok(isDeepStrictEqual(held.result, starting) || isDeepStrictEqual(held.result, failed));
  } else {
    assert.deepEqual(held.result, failed);
  }
  const disabledPage = await rendered(cdp, timeOrigin, [], "运行失败");
  assertFailedPage(disabledPage, failed.status.message, true);
  const delivered = await releaseRetry(cdp, held);
  const page = await rendered(cdp, timeOrigin, [], "运行失败");
  assertFailedPage(page, failed.status.message);
  assert.deepEqual(await readSnapshot(cdp), failed);
  await assertRetryEndpoints(fixture, 0, "fault persists");
  console.log("T05 persistent retry", JSON.stringify({ fault, starting, failed, delivered, page }));
  return failed;
}

async function peerSnapshot(peer) {
  peer.send("SNAPSHOT");
  return JSON.parse(await peer.waitFor("SNAPSHOT"));
}

async function peerFound(peer) {
  const payload = await peer.waitFor("FOUND");
  const observedAt = performance.now();
  const separator = payload.indexOf(" ");
  const unixMs = Number(payload.slice(0, separator));
  return { observedAt, unixMs, snapshot: JSON.parse(payload.slice(separator + 1)) };
}

async function assertFaultRetry(fixture, fault) {
  const { app, peer, cdp, port, debugPort, packets, marker, instanceId } = fixture;
  const sending = fault === "send";
  const expectedStatus = sending ? "运行中" : "运行失败";
  const expectedMessage = {
    network: "无可用网络：T05 注入 network (NetworkUnreachable)",
    bind: `无法绑定设备发现端口 ${port}：T05 注入 bind (AddrInUse)`,
    send: "无法发送设备公告：T05 注入 send (PermissionDenied)",
  }[fault];
  const unprobed = await until(async () => {
    const page = await readUi(cdp);
    return page.status === expectedStatus && page;
  }, `${fault}: initial ${expectedStatus} on A`);
  await assertDesktopAndLoopback(app.child.pid, debugPort);
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  const timeOrigin = await reload(cdp, unprobed.timeOrigin);
  const url = await cdp.evaluate("location.href");
  assert.equal(new URL(url).origin, devUrl, "Debug app uses Vite");
  const initial = await rendered(cdp, timeOrigin, [], expectedStatus);
  const probe = await readProbe(cdp);
  assertWindowListener(probe);
  assert.equal(requestsFor(probe, "snapshot").length, 1);

  let originalA;
  if (sending) {
    const snapshot = await readSnapshot(cdp);
    assertHealthyEmpty(initial, snapshot);
    originalA = (await until(() => packets[0], "A first UDP announcement")).device;
    assert.equal(initial.name, originalA.displayName);
    console.log(
      "T05 healthy empty",
      JSON.stringify({ url, snapshot, page: initial, peerA: originalA }),
    );
  }

  peer.send("GO");
  const peerRunningUnixMs = Number(await peer.waitFor("RUNNING"));
  const { device: peerB } = await until(
    () => packets.find(({ device }) => device.instanceId === instanceId),
    "B first UDP announcement",
  );
  assert.equal(peerB.platform, "Windows");

  let firstFound;
  const failedPeers = sending ? [peerB] : [];
  if (sending) {
    const [joinedPage, found] = await Promise.all([
      rendered(cdp, timeOrigin, [peerB]),
      peerFound(peer),
    ]);
    assert.deepEqual(found.snapshot.peers, [originalA]);
    assert.equal(joinedPage.name, originalA.displayName);
    firstFound = found.snapshot;
    await writeFile(marker, "", { flag: "wx" });
  }

  const failedPage = await rendered(cdp, timeOrigin, failedPeers, "运行失败");
  const firstFailed = await readSnapshot(cdp);
  assert.deepEqual(firstFailed.status, { kind: "failed", message: expectedMessage });
  assert.deepEqual(firstFailed.peers, failedPeers);
  assert.equal(failedPage.name, firstFailed.localName);
  console.log(
    "T05 first failure",
    JSON.stringify({ fault, url, peerRunningUnixMs, peerB, firstFailed, page: failedPage }),
  );
  assertFailedPage(failedPage, expectedMessage);
  const failed = await assertFaultPersists(fixture, fault, firstFailed, timeOrigin);

  if (sending) {
    const bClearedUnixMs = Number(await peer.waitFor("RUNNING", 16_000));
    const lastA = packets.findLast(({ device }) => device.instanceId === originalA.instanceId);
    assert.ok(lastA);
    const empty = await peerSnapshot(peer);
    assert.deepEqual(empty, { ...firstFound, sequence: firstFound.sequence + 1, peers: [] });
    console.log(
      "T05 B expired A",
      JSON.stringify({
        lastA,
        bClearedUnixMs,
        expiryMs: bClearedUnixMs - (performance.timeOrigin + lastA.receivedAt),
        snapshot: empty,
      }),
    );
  }

  await assertFaultRecovery(fixture, fault, { failed, timeOrigin, peerB, originalA });
}

async function assertFaultRecovery(fixture, fault, { failed, timeOrigin, peerB, originalA }) {
  const { app, peer, cdp, packets, marker } = fixture;
  const { pid: aPid } = app.child;
  const { pid: bPid } = peer.child;
  await rm(marker);
  const markerRemovedAt = performance.now();
  const [{ before, held }, a, b, ready] = await Promise.all([
    holdRetry(cdp, 8),
    rendered(cdp, timeOrigin, [peerB]).then((page) => ({ page, observedAt: performance.now() })),
    peerFound(peer),
    until(
      () =>
        packets.find(
          ({ receivedAt, device }) =>
            receivedAt >= markerRemovedAt && device.instanceId !== peerB.instanceId,
        ),
      "A first UDP announcement after clearing the fault",
      5000,
    ),
  ]);
  const peerA = ready.device;
  assert.notEqual(peerA.instanceId, peerB.instanceId);
  assert.equal(peerA.platform, "Windows");
  if (originalA) assert.deepEqual(peerA, originalA);

  const [aSnapshot, bSnapshot] = await Promise.all([readSnapshot(cdp), peerSnapshot(peer)]);
  const starting = nextStarting(failed);
  const running = { ...starting, sequence: starting.sequence + 1, status: { kind: "running" } };
  const joined = { ...running, sequence: running.sequence + 1, peers: [peerB] };
  const recovery = await readProbe(cdp);
  assertRetryEvents(before, recovery, [starting, running, joined]);
  assert.ok([starting, running, joined].some((event) => isDeepStrictEqual(event, held.result)));
  assert.equal(requestsFor(recovery, "retry").length, requestsFor(before, "retry").length + 1);
  assert.deepEqual(aSnapshot, joined);
  assert.equal(a.page.timeOrigin, timeOrigin);
  assert.equal(a.page.name, peerA.displayName);
  assert.equal(a.page.name, failed.localName);
  assert.equal(a.page.status, "运行中");
  assert.equal(a.page.alertVisible, false);
  assert.equal(a.page.retryVisible, false);
  assert.equal(a.page.count, "在线设备（1）");
  assert.deepEqual(a.page.rows, uiRows([peerB]));
  assert.equal(bSnapshot.localName, peerB.displayName);
  assert.deepEqual(bSnapshot.status, { kind: "running" });
  assert.deepEqual(bSnapshot.peers, [peerA]);
  assert.deepEqual(b.snapshot, bSnapshot);
  requireRunning(app, "A");
  requireRunning(peer, "B");
  assert.equal(app.child.pid, aPid);
  assert.equal(peer.child.pid, bPid);

  // Node may observe B's stdout before dispatching the corresponding UDP callback.
  const aMs = Math.max(0, a.observedAt - ready.receivedAt);
  const bMs = Math.max(0, b.observedAt - ready.receivedAt);
  assert.ok(aMs <= 5000 && bMs <= 5000, `mutual recovery time: A ${aMs} ms, B ${bMs} ms`);
  console.log(
    "T05 mutual recovery",
    JSON.stringify({
      fault,
      aPid,
      bPid,
      markerRemovedAt,
      ready,
      a,
      b,
      aMs,
      bMs,
      held,
      aSnapshot,
      bSnapshot,
    }),
  );

  const results = await cdp.evaluate(`Promise.all(Array.from({ length: 8 }, () =>
    window.__TAURI_INTERNALS__.invoke('discovery_retry')))`);
  assert.deepEqual(results, Array(8).fill(joined));
  await twoFrames(cdp);
  const afterConcurrent = await readProbe(cdp);
  const concurrent = requestsFor(afterConcurrent, "retry").slice(
    requestsFor(recovery, "retry").length,
  );
  assert.equal(concurrent.length, 8);
  for (const request of concurrent) {
    assert.deepEqual(request.args, {});
    assert.equal(request.releasedAt, undefined);
    assert.deepEqual(request.result, joined);
    assert.ok(request.callbackAt !== undefined);
  }
  assertRetryEvents(recovery, afterConcurrent, []);
  console.log(
    "T05 concurrent IPC",
    JSON.stringify({ fault, sequence: joined.sequence, requests: concurrent.length, events: 0 }),
  );

  if (fault === "send") {
    await assertLateRetryResponse(fixture, held, timeOrigin, joined, bSnapshot);
  } else {
    await releaseRetry(cdp, held);
    assert.deepEqual(await readUi(cdp), a.page);
  }
  await assertRetryEndpoints(fixture, 1, "recovered");
  await assertRetryCadence(cdp, timeOrigin, peerA, peerB, packets);
}

async function assertLateRetryResponse(
  { cdp, sender, port, peer },
  held,
  timeOrigin,
  joined,
  bSnapshot,
) {
  const [peerB] = joined.peers;
  const peerP = {
    instanceId: "550e8400-e29b-41d4-a716-446655440002",
    displayName: "T05 Peer",
    platform: "Windows",
  };
  const before = await readProbe(cdp);
  await send(sender, port, { type: "announce", ...peerP });
  const peers = [peerB, peerP];
  const [withP, bWithP] = await Promise.all([rendered(cdp, timeOrigin, peers), peerFound(peer)]);
  assert.deepEqual(bWithP.snapshot.peers, [...bSnapshot.peers, peerP]);
  const added = { ...joined, sequence: joined.sequence + 1, peers };
  const whileHeld = await readProbe(cdp);
  assertRetryEvents(before, whileHeld, [added]);
  assert.ok(added.sequence > held.result.sequence);
  assert.equal(whileHeld.requests[held.index].callbackAt, undefined);

  const delivered = await releaseRetry(cdp, held);
  const after = await readUi(cdp);
  assert.deepEqual(after, withP, "late discovery_retry response keeps the newer two-row UI");
  await send(sender, port, { type: "goodbye", instanceId: peerP.instanceId });
  const withoutP = await rendered(cdp, timeOrigin, [peerB]);
  const bWithoutP = await until(async () => {
    const snapshot = await peerSnapshot(peer);
    return isDeepStrictEqual(snapshot.peers, bSnapshot.peers) && snapshot;
  }, "B removes the additional peer");
  const removed = { ...joined, sequence: added.sequence + 1 };
  assertRetryEvents(whileHeld, await readProbe(cdp), [removed]);
  assert.deepEqual(bWithoutP, { ...bSnapshot, sequence: bWithP.snapshot.sequence + 1 });
  console.log(
    "T05 late response",
    JSON.stringify({ added, delivered, page: after, removed, withoutP, bWithoutP }),
  );
}

async function assertRetryCadence(cdp, timeOrigin, peerA, peerB, packets) {
  const page = await rendered(cdp, timeOrigin, [peerB]);
  const before = await readProbe(cdp);
  const observeAfter = performance.now();
  const window = await until(
    async () => {
      assert.deepEqual(await readUi(cdp), page);
      const newPackets = packets.filter(({ receivedAt }) => receivedAt >= observeAfter);
      const enough = [peerA, peerB].every(
        (peer) =>
          newPackets.filter(({ device }) => device.instanceId === peer.instanceId).length >= 4,
      );
      return enough && newPackets;
    },
    "four consecutive recovery announcements per peer",
    18_000,
  );
  await twoFrames(cdp);
  const after = await readProbe(cdp);
  assertRetryEvents(before, after, []);
  assert.equal(requestsFor(after, "snapshot").length, requestsFor(before, "snapshot").length);
  assert.deepEqual(await readUi(cdp), page);
  assertCadence(window, peerA);
  assertCadence(window, peerB);
  console.log(
    "T05 stable recovery",
    JSON.stringify({
      timeOrigin,
      observeAfter,
      rows: page.rows.length,
      snapshotRequests: 0,
      events: 0,
    }),
  );
}

async function closeSocket(socket) {
  try {
    await new Promise((done) => socket.close(done));
  } catch (error) {
    if (error.code !== "ERR_SOCKET_DGRAM_NOT_RUNNING") throw error;
  }
}

async function withDiscoveryFixture(peerExe, verify, fault) {
  const debugPort = await freeDebugPort();
  const temp = await realpath(tmpdir());
  const prefix = fault ? "local-first-t05-" : "local-first-t04-";
  const profile = await mkdtemp(join(temp, prefix));
  const observer = createSocket({ type: "udp4", reuseAddr: true });
  const sender = createSocket("udp4");
  let app;
  let peer;
  let cdp;
  let failure;
  const cleanupErrors = [];
  try {
    const port = await bind(observer, "0.0.0.0");
    const packets = recordAnnouncements(observer, port);
    observer.addMembership(group, loopback);
    await bind(sender, loopback);
    sender.setMulticastInterface(loopback);
    sender.setMulticastLoopback(true);
    sender.setMulticastTTL(1);

    const faults = join(profile, "faults");
    const marker = fault ? join(faults, fault) : undefined;
    if (marker) {
      await mkdir(faults);
      if (fault !== "send") await writeFile(marker, "", { flag: "wx" });
    }
    app = launch(executable, [], {
      [discoveryPort]: String(port),
      [faultDirectory]: marker ? faults : undefined,
      WEBVIEW2_USER_DATA_FOLDER: profile,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-address=${loopback} --remote-debugging-port=${debugPort}`,
    });
    app.child.stdout.resume();
    peer = launchPeer(resolve(peerExe), port);
    const instanceId = await peer.waitFor("WAITING");
    assert.match(instanceId, uuid);
    const pid = app.child.pid;
    assert.notEqual(pid, peer.child.pid);
    console.log(
      "launch",
      JSON.stringify({
        fault,
        aPid: pid,
        bPid: peer.child.pid,
        udpPort: port,
        debugPort,
        profile,
        marker,
        bInstanceId: instanceId,
      }),
    );
    cdp = await attach(app, debugPort);
    await verify({ app, peer, cdp, port, debugPort, packets, sender, marker, instanceId });
  } catch (error) {
    failure = error;
  } finally {
    cdp?.close();
    const results = await Promise.allSettled([
      stopProcess(app, "A", () =>
        exec(
          "powershell.exe",
          [
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            `[void](Get-Process -Id ${app.child.pid} -ErrorAction Stop).CloseMainWindow()`,
          ],
          windowsOptions,
        ),
      ),
      stopProcess(peer, "B", () => peer.send("STOP")),
      closeSocket(observer),
      closeSocket(sender),
    ]);
    cleanupErrors.push(
      ...results.filter(({ status }) => status === "rejected").map(({ reason }) => reason),
    );
    try {
      const path = await realpath(profile);
      assert.equal(dirname(path), temp);
      assert.ok(basename(path).startsWith(prefix));
      await rm(path, { recursive: true, force: true, maxRetries: 4, retryDelay: 150 });
    } catch (error) {
      cleanupErrors.push(error);
    }
  }
  if (cleanupErrors.length) {
    const cleanupError = new AggregateError(cleanupErrors, "fixture cleanup failed");
    if (!failure) throw cleanupError;
    console.error(cleanupError);
  }
  if (failure) throw failure;
}

async function assertDiscoverySync({
  app,
  peer,
  cdp,
  port,
  debugPort,
  packets,
  sender,
  instanceId,
}) {
  const pid = app.child.pid;
  const initial = await until(async () => {
    const page = await readUi(cdp);
    return page.status === "运行中" && page;
  }, "A running before B starts");
  const runningUrl = await cdp.evaluate("location.href");
  assert.equal(new URL(runningUrl).origin, devUrl, "Debug app uses Vite");
  assert.match(initial.name, /^Windows · [A-F0-9]{4}$/u);
  assert.equal(initial.count, "在线设备（0）");
  const { device: peerA } = await until(() => packets[0], "A first UDP announcement");
  assert.equal(peerA.displayName, initial.name);
  assert.equal(peerA.platform, "Windows");
  const initialNativeIds = await cdp.evaluate(`Object.getOwnPropertyNames(
    window.__internal_unstable_listeners_object_id__?.['discovery-changed'] ?? {}).map(Number)`);
  console.log(
    "initial document",
    JSON.stringify({
      attachedUrl: cdp.attachedUrl,
      runningUrl,
      timeOrigin: initial.timeOrigin,
      peerA,
      initialNativeIds,
    }),
  );
  await assertDesktopAndLoopback(pid, debugPort);
  await assertSingleEndpoint(pid, port);

  await cdp.command("Page.enable");
  const { joined, peerB, timeOrigin } = await assertSubscriptionOrderAndLateSnapshot(
    cdp,
    initial,
    peer,
    instanceId,
    packets,
  );
  const current = await assertReloadKeepsOneListener(cdp, joined, timeOrigin);
  requireRunning(app, "A");
  assert.equal(app.child.pid, pid);
  await assertSingleEndpoint(pid, port);
  await assertQuietHeartbeats(cdp, peer, peerA, peerB, joined, packets);
  const finalSnapshot = await assertFullSnapshotsForVisibleChanges(
    cdp,
    sender,
    port,
    joined,
    current,
  );
  await assertStatusSnapshotRenders(cdp, finalSnapshot, current.timeOrigin);
}

async function main() {
  assert.equal(process.platform, "win32", "this acceptance test uses Windows and WebView2");
  const [, , peerExe, mode] = process.argv;
  assert.ok(
    peerExe && (mode === undefined || mode === "--retry"),
    "usage: node apps/desktop/tests/discovery-sync.mjs <Core test executable> [--retry]",
  );
  await Promise.all([access(executable), access(peerExe)]);

  if (mode === "--retry") {
    for (const fault of ["network", "bind", "send"]) {
      await withDiscoveryFixture(peerExe, (fixture) => assertFaultRetry(fixture, fault), fault);
    }
    console.log("T05 WebView2 discovery retry passed");
  } else {
    await withDiscoveryFixture(peerExe, assertDiscoverySync);
    console.log("T04 WebView2 discovery sync passed");
  }
}

await main();
