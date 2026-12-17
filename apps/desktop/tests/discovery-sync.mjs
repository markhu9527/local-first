import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createSocket } from "node:dgram";
import { once } from "node:events";
import { access, mkdtemp, realpath, rm } from "node:fs/promises";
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

async function assertSingleEndpoint(pid, port) {
  const endpoints = (await netstat("udp")).filter(
    (parts) => parts[0] === "UDP" && parts[1].endsWith(`:${port}`) && parts[3] === String(pid),
  );
  assert.equal(endpoints.length, 1, `A UDP endpoints at ${port}`);
  console.log("A UDP endpoint", { pid, endpoint: endpoints[0][1] });
}

function launchPeer(peerExe, port) {
  const proc = launch(
    peerExe,
    ["--exact", "discovery::loopback_tests::peer_child", "--ignored", "--nocapture"],
    {
      [discoveryPort]: String(port),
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
    waitFor: (kind) =>
      until(
        () => {
          requireRunning(proc, "B");
          const failure = messages.find((line) => line.startsWith("FAILED "));
          assert.equal(failure, undefined);
          const index = messages.findIndex((line) => line.startsWith(`${kind} `));
          if (index >= 0) return messages.splice(index, 1)[0].slice(kind.length + 1);
        },
        `B ${kind}`,
        5000,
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
    const isListen = command === "plugin:event|listen";
    if (!isSnapshot && !isListen && command !== "plugin:event|unlisten")
      return nativeFetch(input, init);
    const args = JSON.parse(init.body);
    if (!isSnapshot && args.event !== event) return nativeFetch(input, init);

    const record = {
      index: requests.length,
      command: isSnapshot ? "snapshot" : isListen ? "listen" : "unlisten",
      requestedAt: performance.now(),
      eventId: args.eventId,
      handlerId: args.handler,
    };
    requests.push(record);
    if (isListen) {
      watchCallback(args.handler, ({ id, payload }) => {
        appCallbacks.push({ id, payload: structuredClone(payload), handledAt: performance.now() });
      });
    } else if (isSnapshot) {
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
    if (gateResponses && (isListen || isSnapshot)) {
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
  return {
    timeOrigin: performance.timeOrigin,
    name: name?.textContent.trim(),
    nameVisible: visible(name),
    status: status?.textContent.trim(),
    statusVisible: visible(status),
    alert: alert?.textContent.trim(),
    alertVisible: visible(alert),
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

async function closeSocket(socket) {
  try {
    await new Promise((done) => socket.close(done));
  } catch (error) {
    if (error.code !== "ERR_SOCKET_DGRAM_NOT_RUNNING") throw error;
  }
}

async function main() {
  assert.equal(process.platform, "win32", "this acceptance test uses Windows and WebView2");
  const peerExe = process.argv[2];
  assert.ok(peerExe, "usage: node apps/desktop/tests/discovery-sync.mjs <Core test executable>");
  await Promise.all([access(executable), access(peerExe)]);

  const debugPort = await freeDebugPort();
  const temp = await realpath(tmpdir());
  const profile = await mkdtemp(join(temp, "local-first-t04-"));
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

    app = launch(executable, [], {
      [discoveryPort]: String(port),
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
        aPid: pid,
        bPid: peer.child.pid,
        udpPort: port,
        debugPort,
        profile,
        bInstanceId: instanceId,
      }),
    );
    cdp = await attach(app, debugPort);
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
      assert.ok(basename(path).startsWith("local-first-t04-"));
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
  console.log("T04 WebView2 discovery sync passed");
}

await main();
