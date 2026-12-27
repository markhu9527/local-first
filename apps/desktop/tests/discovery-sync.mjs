import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createSocket } from "node:dgram";
import { once } from "node:events";
import { writeFileSync } from "node:fs";
import {
  access,
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  realpath,
  rename,
  rm,
  writeFile,
} from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";
import { isDeepStrictEqual, promisify } from "node:util";
import { assertDeviceMenu } from "./device-menu.mjs";
import { assertFileDrag } from "./file-drag.mjs";
import { verifyTextPair } from "./text-transfer.mjs";
import { offer, runFlows } from "./transfer-acceptance.mjs";
import { runLoad } from "./transfer-load.mjs";
import { preparePairFiles, verifyFilePair } from "./transfer-pair.mjs";
import { progressFrames, readDeviceProgress } from "./transfer-progress.mjs";
import { assertPanel } from "./transfer-panel.mjs";
import { setTheme, toggleSettings, twoFrames } from "./ui.mjs";

// Run from the repository root. Two-desktop --pair and --text need no Core peer.
const executable = resolve("target/debug/local-first.exe");
const releaseExecutable = resolve("target/release/local-first.exe");
const loopback = "127.0.0.1";
const group = "239.255.42.99";
const discoveryPort = "LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT";
const faultDirectory = "LOCAL_FIRST_DISCOVERY_FAULT_DIR";
const networkStateFile = "LOCAL_FIRST_DISCOVERY_NETWORK_STATE_FILE";
const testDevPortEnv = "LOCAL_FIRST_TEST_DEV_PORT";
const testPickFilesEnv = "LOCAL_FIRST_TEST_PICK_FILES";
const titlebarEnv = "LOCAL_FIRST_WINDOWS_TITLEBAR";
const titlebarMode = process.env[titlebarEnv] === "custom" ? "custom" : "dwm";
const defaultDevPort = 1420;

function parseTestDevPort(value) {
  if (value === undefined || value === "") return defaultDevPort;
  assert.match(String(value), /^[1-9][0-9]{0,4}$/u, `${testDevPortEnv} must be a port number`);
  const port = Number(value);
  assert.ok(port >= 1 && port <= 65535, `${testDevPortEnv} must be a port number`);
  return port;
}

const devPort = parseTestDevPort(process.env[testDevPortEnv]);
const devUrl = `http://${loopback}:${devPort}`;
const releaseOrigin = "http://tauri.localhost";
const pollIntervalMs = 35;
const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu;
const deviceIdPattern = /^[A-Z2-7]{51}[AQ]$/u;
const platformLabels = {
  windows: "Windows",
  macos: "macOS",
  linux: "Linux",
  android: "Android",
  ios: "iOS",
  unknown: "未知设备",
};
const exec = promisify(execFile);
const windowsOptions = { windowsHide: true, timeout: 5000 };
const decoder = new TextDecoder("utf-8", { fatal: true });

async function until(probe, description, timeout = 12_000) {
  const deadline = performance.now() + timeout;
  do {
    const result = await probe();
    if (result) return result;
    await sleep(pollIntervalMs);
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
  child.once("exit", (code, signal) => {
    proc.exit = { code, signal, observedAt: performance.now() };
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

async function attach(app, debugPort, { timeout, inspect, origin } = {}) {
  const expectedOrigin =
    app.desktopPath?.toLowerCase() === releaseExecutable.toLowerCase() ? releaseOrigin : devUrl;
  if (origin !== undefined) assert.equal(origin, expectedOrigin);
  const deadline = performance.now() + (timeout ?? 12_000);
  let lastProbe;
  const target = await until(
    async () => {
      requireRunning(app, "A");
      await inspect?.();
      try {
        const owned = await ownedProcesses(app);
        const desktops = owned.filter((entry) => isDesktopProcess(app, entry));
        lastProbe = `found ${desktops.length} desktop processes`;
        if (desktops.length !== 1) return;
        [app.desktop] = desktops;
        const listeners = await tcpListeners(debugPort);
        lastProbe = `found ${listeners.length} TCP listeners on port ${debugPort}`;
        if (listeners.length !== 1) return;
        const listener = await assertDesktopAndLoopback(app.desktop.pid, debugPort);
        await assertCdpListener(app, listener);
        const response = await fetch(`http://${loopback}:${debugPort}/json/list`, {
          signal: AbortSignal.timeout(800),
        });
        if (!response.ok) {
          lastProbe = `DevTools returned HTTP ${response.status}`;
          return;
        }
        const pages = (await response.json()).filter((tab) => {
          if (tab.type !== "page" || !tab.webSocketDebuggerUrl || !tab.id) return false;
          try {
            return new URL(tab.url).origin === expectedOrigin;
          } catch {
            return false;
          }
        });
        if (pages.length > 1) throw new Error(`expected one ${expectedOrigin} page`);
        lastProbe = `waiting for a WebView2 page at ${expectedOrigin}`;
        return pages[0];
      } catch (error) {
        if (String(error).includes("expected one")) throw error;
        lastProbe = String(error).slice(0, 400);
        return;
      }
    },
    "WebView2 DevTools endpoint",
    Math.max(0, deadline - performance.now()),
  ).catch((error) => {
    if (lastProbe) console.error("Last WebView2 probe:", lastProbe);
    throw error;
  });
  const listeners = await tcpListeners(debugPort);
  assert.equal(listeners.length, 1);
  assert.equal(listeners[0].address, `${loopback}:${debugPort}`);
  await assertCdpListener(app, listeners[0]);
  const url = new URL(target.webSocketDebuggerUrl);
  assert.equal(url.hostname, loopback);
  assert.equal(Number(url.port), debugPort);
  assert.ok(target.id, "CDP target id");
  assert.equal(url.pathname, `/devtools/page/${target.id}`);

  const socket = new WebSocket(url);
  try {
    await once(socket, "open", { signal: AbortSignal.timeout(3000) });
  } catch (error) {
    socket.close();
    throw error;
  }
  const pending = new Map();
  const listenersByMethod = new Map();
  let nextId = 0;
  socket.addEventListener("message", ({ data }) => {
    const { id, result, error, method, params } = JSON.parse(data);
    listenersByMethod.get(method)?.(params);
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
  const cdp = {
    command,
    attachedUrl: target.url,
    listen(method, callback) {
      listenersByMethod.set(method, callback);
      return () => listenersByMethod.delete(method);
    },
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
  try {
    // DevTools can list the destination while the execution context is still about:blank.
    await until(async () => {
      const page = await cdp
        .evaluate(`({
          href: location.href,
          ready: document.readyState !== "loading" && typeof window.__TAURI_INTERNALS__?.invoke === "function"
        })`)
        .catch(() => undefined);
      if (!page?.href || page.href === "about:blank") return false;
      const url = new URL(page.href);
      assert.equal(url.origin, expectedOrigin, `page origin (${url.protocol})`);
      return page.ready;
    }, `Tauri page at ${expectedOrigin}`);
  } catch (error) {
    cdp.close();
    throw error;
  }
  return cdp;
}

async function netstat(protocol) {
  const { stdout } = await exec("netstat.exe", ["-ano", "-p", protocol], windowsOptions);
  return stdout.split(/\r?\n/u).map((line) => line.trim().split(/\s+/u));
}

async function tcpListeners(port) {
  return (await netstat("tcp"))
    .filter((parts) => parts[3] === "LISTENING" && parts[1].endsWith(`:${port}`))
    .map((parts) => ({ address: parts[1], pid: Number(parts[4]) }));
}

async function ipv4ListenersFor(pid) {
  return (await netstat("tcp"))
    .filter((parts) => parts[3] === "LISTENING" && Number(parts[4]) === pid)
    .map((parts) => parts[1]);
}

async function transferPortOf(pid, host = loopback) {
  const listeners = await until(async () => {
    const found = await ipv4ListenersFor(pid);
    return found.length ? found : undefined;
  }, `desktop ${pid} TCP listener`);
  assert.equal(listeners.length, 1, `desktop ${pid} TCP listeners`);
  const match = new RegExp(`^${host.replaceAll(".", "\\.")}:([0-9]+)$`, "u").exec(listeners[0]);
  assert.ok(match, `desktop ${pid} listener ${listeners[0]}`);
  const port = Number(match[1]);
  assert.ok(Number.isInteger(port) && port >= 1 && port <= 65535, `desktop ${pid} transfer port`);
  return port;
}

async function assertCdpListener(app, listener) {
  const { pid, address } = listener;
  assert.notEqual(pid, app.desktop.pid);
  const owner = (await ownedProcesses(app)).find((entry) => entry.pid === pid);
  assert.equal(basename(owner?.path ?? "").toLowerCase(), "msedgewebview2.exe");
  const endpoints = await ipv4ListenersFor(pid);
  assert.ok(endpoints.includes(address), `dynamic listener ${address} for WebView2 ${pid}`);
  console.log(
    "T13 listener probe",
    JSON.stringify({ desktopPid: app.desktop.pid, pid, endpoints }),
  );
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
  const listeners = await tcpListeners(debugPort);
  assert.deepEqual(
    listeners.map(({ address }) => address),
    [`${loopback}:${debugPort}`],
  );
  console.log("native window and DevTools", { pid, title, endpoint: listeners[0].address });
  return listeners[0];
}

function udpEndpoints(entries, pid, port) {
  return entries.filter(
    (parts) => parts[0] === "UDP" && parts[1].endsWith(`:${port}`) && parts[3] === String(pid),
  );
}

async function assertSingleEndpoint(pid, port, label = "A") {
  const endpoints = udpEndpoints(await netstat("udp"), pid, port);
  assert.equal(endpoints.length, 1, `${label} UDP endpoints at ${port}`);
  console.log(`${label} UDP endpoint`, { pid, endpoint: endpoints[0][1] });
}

function launchPeer(peerExe, port, identityDir) {
  const proc = launch(
    peerExe,
    ["--exact", "discovery::loopback_tests::peer_child", "--ignored", "--nocapture"],
    {
      [discoveryPort]: String(port),
      [faultDirectory]: undefined,
      [networkStateFile]: undefined,
      LOCAL_FIRST_IDENTITY_DIR: identityDir,
    },
    "pipe",
  );
  const messages = [];
  const prefix = "DISCOVERY_TEST ";
  const lines = createInterface({ input: proc.child.stdout });
  lines.on("line", (line) => {
    if (!line.startsWith(prefix)) return;
    const [tag, ...parts] = line.slice(prefix.length).split(" ");
    const payload = parts.join(" ");
    if (tag === "WAITING") proc.instanceId = payload;
    messages.push({ tag, payload, observedAt: performance.now() });
  });
  proc.child.stdin.on("error", (error) => {
    proc.error = error;
  });
  const waitForMessage = (kind, timeout = 5000, after = 0) =>
    until(
      () => {
        requireRunning(proc, "B");
        const failure = messages.find(({ tag }) => tag === "FAILED");
        assert.equal(failure, undefined);
        const index = messages.findIndex(
          ({ tag, observedAt }) => tag === kind && observedAt >= after,
        );
        if (index >= 0) return messages.splice(index, 1)[0];
      },
      `B ${kind}`,
      timeout,
    );
  return Object.assign(proc, {
    send: (command) => {
      requireRunning(proc, "B");
      proc.child.stdin.write(`${command}\n`);
    },
    waitForMessage,
    waitFor: async (kind, timeout) => (await waitForMessage(kind, timeout)).payload,
  });
}

async function bind(socket, address) {
  socket.bind(0, address);
  await once(socket, "listening", { signal: AbortSignal.timeout(3000) });
  return socket.address().port;
}

function rowOf({ deviceId, displayName, platform }) {
  return { deviceId, displayName, platform };
}

function testAnnouncement(displayName) {
  return {
    deviceId: "A".repeat(52),
    instanceId: crypto.randomUUID(),
    displayName,
    platform: "windows",
  };
}

function goodbyeOf({ deviceId, instanceId }) {
  return { type: "goodbye", deviceId, instanceId };
}

function recordAnnouncements(observer, port, goodbyes) {
  const packets = [];
  observer.on("message", (bytes, source) => {
    const receivedAt = performance.now();
    if (source.address !== loopback || source.port !== port || bytes.length > 512) return;
    try {
      const wire = decoder.decode(bytes);
      const { version, type, deviceId, instanceId, displayName, platform } = JSON.parse(wire);
      if (version !== 2 || !deviceIdPattern.test(deviceId) || !uuid.test(instanceId)) return;
      if (type === "goodbye") goodbyes.push({ receivedAt, deviceId, instanceId, wire });
      if (type === "announce" && typeof displayName === "string" && typeof platform === "string") {
        packets.push({ receivedAt, wire, device: { deviceId, instanceId, displayName, platform } });
      }
    } catch {
      // The receiver also ignores invalid datagrams.
    }
  });
  return packets;
}

// CDP installs this before React. The Tauri event probe also sees stale native IDs even
// when no JS callback for them exists in this document.
function installProbe(gateResponses, snapshotError, interceptReveal) {
  if (window !== window.top) return;
  const event = "discovery-changed";
  const transferEvents = ["transfers-changed", "transfer-progress"];
  const transferActive = { "transfers-changed": 0, "transfer-progress": 0 };
  const transferListeners = new Map();
  const transferReads = [];
  const sends = [];
  const resends = [];
  const changes = [];
  const drops = [];
  const dragListeners = new Set();
  const cancels = [];
  const dismisses = [];
  const reveals = [];
  let transferNativeListens = 0;
  let dragNative = 0;
  let holdNextSend = false;
  let holdNextResend = false;
  let holdNextCancel = false;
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
    if (this === window && transferEvents.includes(type) && typeof listener === "function") {
      transferActive[type] += 1;
      transferListeners.set(listener, type);
    }
    if (this === window && type === "file-drag" && typeof listener === "function") {
      dragListeners.add(listener);
    }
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
    const transferType = this === window && transferListeners.get(listener);
    if (transferType) {
      transferListeners.delete(listener);
      transferActive[transferType] -= 1;
    }
    if (this === window && type === "file-drag") dragListeners.delete(listener);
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
    if (this === window && message.type === "transfers-changed") {
      changes.push(structuredClone(message.detail));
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
      transfer: {
        active: [transferActive["transfers-changed"], transferActive["transfer-progress"]],
        reads: transferReads,
        nativeListens: transferNativeListens,
      },
      sends,
      resends,
      changes,
      drops,
      dragActive: dragListeners.size,
      dragNative,
      cancels,
      dismisses,
      reveals,
    }),
    release(index) {
      const release = gates.get(index);
      if (!release) throw new Error(`no response held for request ${index}`);
      return release();
    },
    holdNextSend() {
      if (holdNextSend) throw new Error("already holding the next send");
      holdNextSend = true;
    },
    releaseSend() {
      const release = gates.get("send:0");
      if (!release) throw new Error("no send response held");
      return release();
    },
    holdNextResend() {
      if (holdNextResend) throw new Error("already holding the next resend");
      holdNextResend = true;
    },
    releaseResend() {
      const release = gates.get("resend:0");
      if (!release) throw new Error("no resend response held");
      return release();
    },
    holdNextCancel() {
      if (holdNextCancel) throw new Error("already holding the next cancel");
      holdNextCancel = true;
    },
    releaseCancel() {
      const release = gates.get("cancel:0");
      if (!release) throw new Error("no cancel response held");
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
    if (command === "transfer_retry" || command === "transfer_send_drop") {
      const args = JSON.parse(init.body);
      const record = { args, result: undefined, error: undefined };
      const isRetry = command === "transfer_retry";
      (isRetry ? resends : drops).push(record);
      const holdResend = isRetry && holdNextResend;
      if (holdResend) holdNextResend = false;
      if (holdResend) {
        await new Promise((resolve) => {
          const release = () => {
            gates.delete("resend:0");
            resolve();
          };
          gates.set("resend:0", release);
        });
      }
      const response = await nativeFetch(input, init);
      try {
        const body = await response.clone().text();
        if (response.headers.get("Tauri-Response") !== "ok")
          record.error = body ? JSON.parse(body) : body;
        else record.result = body ? JSON.parse(body) : null;
      } catch (error) {
        record.error = String(error);
      }
      return response;
    }
    if (command === "transfer_reveal") {
      const args = JSON.parse(init.body);
      reveals.push({ transferId: args.transferId });
      if (interceptReveal) {
        return new Response(JSON.stringify({ code: "fileMoved" }), {
          status: 200,
          headers: { "Tauri-Response": "error", "Content-Type": "application/json" },
        });
      }
      return nativeFetch(input, init);
    }
    if (command === "transfer_dismiss") {
      const args = JSON.parse(init.body);
      dismisses.push(args.transferId === undefined ? {} : { transferId: args.transferId });
      return nativeFetch(input, init);
    }
    if (command === "transfer_cancel") {
      const args = JSON.parse(init.body);
      cancels.push({ transferId: args.transferId });
      const holdCancel = holdNextCancel;
      if (holdCancel) holdNextCancel = false;
      if (holdCancel) {
        await new Promise((resolve) => {
          const release = () => {
            gates.delete(`cancel:${cancels.length - 1}`);
            resolve();
          };
          gates.set(`cancel:${cancels.length - 1}`, release);
        });
      }
      return nativeFetch(input, init);
    }
    if (command === "transfer_pick_and_send") {
      const args = JSON.parse(init.body);
      const record = { args, result: undefined, error: undefined };
      sends.push(record);
      const holdSend = holdNextSend;
      if (holdSend) holdNextSend = false;
      const response = await nativeFetch(input, init);
      try {
        const body = await response.clone().text();
        if (response.headers.get("Tauri-Response") !== "ok")
          record.error = body ? JSON.parse(body) : body;
        else record.result = body ? JSON.parse(body) : null;
      } catch (error) {
        record.error = String(error);
      }
      if (holdSend) {
        await new Promise((resolve) => {
          const release = () => {
            gates.delete(`send:${sends.length - 1}`);
            resolve();
          };
          gates.set(`send:${sends.length - 1}`, release);
        });
      }
      return response;
    }
    if (command === "transfer_snapshot") {
      const response = await nativeFetch(input, init);
      try {
        const body = await response.clone().text();
        if (response.headers.get("Tauri-Response") !== "ok") errors.push(`${command}: ${body}`);
        else transferReads.push(body ? JSON.parse(body) : null);
      } catch (error) {
        errors.push(`${command}: ${error}`);
      }
      return response;
    }
    const isSnapshot = command === "discovery_snapshot";
    if (isSnapshot && snapshotError) {
      return new Response(JSON.stringify(snapshotError), {
        headers: { "Content-Type": "application/json", "Tauri-Response": "error" },
      });
    }
    const isRetry = command === "discovery_retry";
    const isListen = command === "plugin:event|listen";
    if (!isSnapshot && !isRetry && !isListen && command !== "plugin:event|unlisten")
      return nativeFetch(input, init);
    const args = JSON.parse(init.body);
    if (isListen && transferEvents.includes(args.event)) transferNativeListens += 1;
    if (
      isListen &&
      (args.event === "file-drag" || String(args.event ?? "").startsWith("tauri://drag-"))
    )
      dragNative += 1;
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
  const name = document.querySelector(".local .device-name");
  const status = document.querySelector('[role="status"]');
  const alert = document.querySelector('[role="alert"]');
  const count = document.querySelector(".sidebar-header .count");
  const visible = (node) =>
    !!node?.getClientRects().length && getComputedStyle(node).visibility === "visible";
  const emptyHint = document.querySelector(".message > p");
  const devices = (selector) =>
    [...document.querySelectorAll(selector)].map((button) => ({
      visible: visible(button),
      name: button.querySelector(".device-name")?.textContent.trim(),
      title: button.title,
      iconVisible: visible(button.querySelector("svg.device-icon")),
      platform: button.querySelector("svg.device-icon")?.dataset.platform,
      description: button.getAttribute("aria-description"),
    }));
  const retry = [...document.querySelectorAll("button")].find(
    (button) => button.textContent.trim() === "重试",
  );
  return {
    timeOrigin: performance.timeOrigin,
    url: location.href,
    name: name?.textContent.trim(),
    nameVisible: visible(name),
    status: status?.textContent.trim(),
    statusVisible: visible(status?.querySelector("svg")),
    statusHint: status?.title,
    alert: alert?.textContent.trim(),
    alertVisible: visible(alert),
    emptyHint: visible(emptyHint) && emptyHint.textContent.trim(),
    emptyList: document.querySelector(".sidebar-empty")?.textContent,
    message: document.querySelector(".message strong")?.textContent,
    scanning: visible(document.querySelector(".pulse")),
    retryVisible: visible(retry),
    retryDisabled: retry?.disabled ?? false,
    count: count ? Number(count.textContent) : null,
    countVisible: visible(count),
    rows: devices('ul[aria-label="在线设备"] > li > button.device-row'),
    pins: devices(".peers button"),
  };
}

const readUi = (cdp) => cdp.evaluate(`(${inspectUi.toString()})()`);
const uiRows = (peers) =>
  peers.map(({ displayName, platform }) => ({
    visible: true,
    name: displayName,
    title: displayName,
    iconVisible: true,
    platform,
    description: `${platformLabels[platform]}，在线`,
  }));
const readSnapshot = (cdp) =>
  cdp.evaluate("window.__TAURI_INTERNALS__.invoke('discovery_snapshot')");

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

async function observePage(cdp, matches, description, timeout) {
  return until(
    async () => {
      const requestedAt = performance.now();
      const page = await readUi(cdp);
      const observedAt = performance.now();
      if (matches(page)) {
        return {
          page,
          requestedAt,
          observedAt,
          requestMs: observedAt - requestedAt,
          pollIntervalMs,
        };
      }
    },
    description,
    timeout,
  );
}

async function observeRendered(cdp, timeOrigin, peers, status = "发现中", timeout) {
  const rows = uiRows(peers);
  const sample = await observePage(
    cdp,
    (page) =>
      page.timeOrigin === timeOrigin &&
      page.status === status &&
      isDeepStrictEqual(page.rows, rows),
    `rendered ${status} with ${peers.length} peer(s)`,
    timeout,
  );
  assert.ok(sample.page.nameVisible && sample.page.statusVisible);
  assert.equal(sample.page.statusHint, status);
  assert.deepEqual(sample.page.pins, rows);
  const running = status === "发现中";
  assert.equal(sample.page.count, running ? peers.length : null);
  assert.equal(sample.page.countVisible, running);
  return sample;
}

async function rendered(cdp, timeOrigin, peers, status) {
  return (await observeRendered(cdp, timeOrigin, peers, status)).page;
}

function assertWindowListener(probe, strict = true) {
  assert.deepEqual(requestsFor(probe, "listen"), []);
  assert.deepEqual(requestsFor(probe, "unlisten"), []);
  assert.deepEqual(
    probe.windowListenerChanges.map(({ action }) => action),
    strict ? ["add", "remove", "add"] : ["add"],
  );
  const [first, removed] = probe.windowListenerChanges;
  const current = probe.windowListenerChanges.at(-1);
  if (strict) {
    assert.equal(removed.id, first.id);
    assert.notEqual(first.id, current.id);
  }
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
  const starting = await rendered(cdp, abandoned.timeOrigin, [], "正在启动发现服务");
  assert.equal(starting.message, undefined);
  assert.equal(starting.emptyList, undefined);
  assert.equal(starting.scanning, true);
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
  assert.equal(old.localPlatform, "windows");
  assert.deepEqual(old.peers, []);

  peer.send("GO");
  const running = await peer.waitFor("RUNNING");
  const { device: peerB } = await until(
    () => packets.find(({ device }) => device.instanceId === instanceId),
    "B first UDP announcement",
  );
  assert.equal(peerB.platform, "windows");
  const pageBeforeOldRead = await rendered(cdp, timeOrigin, [peerB]);
  const beforeOldRead = await readProbe(cdp);
  const joined = { ...old, sequence: old.sequence + 1, peers: [rowOf(peerB)] };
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
  assert.equal(pageAfterOldRead.count, 1);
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
  assert.deepEqual(peerSnapshot.peers, [rowOf(peerA)]);
  console.log("B snapshot", JSON.stringify(peerSnapshot));

  const beforeSnapshot = await readSnapshot(cdp);
  assert.deepEqual(beforeSnapshot, joined);
  const beforePage = await readUi(cdp);
  assert.equal(beforePage.count, 1);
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
    sender.send(JSON.stringify({ version: 2, ...message }), port, group, (error) => {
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
  const added = testAnnouncement("T04 Peer");
  const renamed = { ...added, displayName: "T04 Renamed" };
  const restarted = { ...renamed, instanceId: crypto.randomUUID() };
  const future = { ...restarted, platform: "future-os" };
  const change = async (prior, label, peers, ...messages) => {
    await cdp.evaluate("window.__discoverySyncProbe.clearDispatchIds()");
    const before = await readProbe(cdp);
    for (const message of messages) await send(sender, port, message);
    await rendered(cdp, timeOrigin, peers);
    await twoFrames(cdp);
    const page = await readUi(cdp);
    const after = await readProbe(cdp);
    const appCallbacks = after.appCallbacks.slice(before.appCallbacks.length);
    assert.equal(after.appCallbacks.length - before.appCallbacks.length, 1);
    const snapshot = appCallbacks[0].payload;
    assert.equal(snapshot.sequence, prior.sequence + 1);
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
      sequence: prior.sequence + 1,
      localName: baseline.localName,
      localPlatform: baseline.localPlatform,
      status: { kind: "running" },
      peers,
    });
    assert.equal(requestsFor(after, "snapshot").length, requestsFor(before, "snapshot").length);
    assert.equal(page.timeOrigin, timeOrigin);
    assert.equal(page.count, peers.length);
    assert.deepEqual(page.rows, uiRows(peers));
    assert.deepEqual(page.pins, uiRows(peers));
    return snapshot;
  };
  const joined = await change(baseline, "join", [peerB, rowOf(added)], {
    type: "announce",
    ...added,
  });
  await cdp.evaluate('document.querySelector(".device-list li:nth-child(2) button").click()');
  await twoFrames(cdp);
  await assertSelection(cdp, 1);
  const prior = await change(joined, "rename", [peerB, rowOf(renamed)], {
    type: "announce",
    ...renamed,
  });
  await assertSelection(cdp, 1);
  const snapshot = await change(
    prior,
    "restart, stale goodbyes and unknown platform",
    [peerB, { ...rowOf(renamed), platform: "unknown" }],
    { type: "announce", ...restarted },
    goodbyeOf(added),
    goodbyeOf(added),
    { type: "announce", ...future },
  );
  assert.equal(snapshot.peers[1].platform, "unknown");
  await assertSelection(cdp, 1);
  const removed = await change(snapshot, "goodbye", [peerB], goodbyeOf(restarted));
  await assertSelection(cdp);
  return removed;
}

async function assertTitlebar(cdp, expected = titlebarMode) {
  await until(
    () => cdp.evaluate(`!!document.querySelector('.titlebar[data-controls="${expected}"]')`),
    `titlebar mode ${expected}`,
  );
  const native = expected === "dwm";
  if (native) {
    // 模拟晚于新布局到达的初始快照，不应挂载第二组按钮。
    await cdp.evaluate(`window.dispatchEvent(new CustomEvent("titlebar-changed",
      {detail: { mode: "custom", revision: 0 }}))`);
    await twoFrames(cdp);
  }
  const bar = await cdp.evaluate(`({
    height: document.querySelector(".titlebar").offsetHeight,
    iconHeight: document.querySelector(".brand img").offsetHeight,
    buttons: [...document.querySelectorAll(".titlebar button")]
      .map(button => [button.getAttribute("aria-label"), button.offsetHeight]),
    iconOnly: [...document.querySelectorAll(".titlebar button")].every(button =>
      button.title === button.getAttribute("aria-label") &&
      !button.textContent.trim() && button.querySelector("svg")?.getClientRects().length)
  })`);
  assert.equal(bar.height, 40);
  assert.equal(bar.iconHeight, 24);
  assert.equal(bar.iconOnly, true);
  assert.deepEqual(bar.buttons, [
    ["传输", 32],
    ["设置", 32],
    ...(native
      ? []
      : [
          ["最小化", 40],
          ["最大化", 40],
          ["关闭", 40],
        ]),
  ]);

  async function checkMaximized(maximized) {
    await until(
      async () =>
        (await cdp.evaluate('window.__TAURI_INTERNALS__.invoke("plugin:window|is_maximized")')) ===
        maximized,
      `real maximized state ${maximized}`,
    );
    if (!native) {
      const label = maximized ? "还原" : "最大化";
      await until(
        () => cdp.evaluate(`!!document.querySelector('.titlebar button[aria-label="${label}"]')`),
        `titlebar action ${label}`,
      );
    }
    await twoFrames(cdp);
  }

  for (const maximized of [true, false]) {
    const point = await cdp.evaluate(`(() => {
      const { x, y, width, height } = document.querySelector(".brand img").getBoundingClientRect();
      return { x: x + width / 2, y: y + height / 2 };
    })()`);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await cdp.command("Input.dispatchMouseEvent", {
        type,
        ...point,
        button: "left",
        clickCount: 2,
      });
    }
    await checkMaximized(maximized);
  }
  if (!native) {
    await cdp.evaluate('document.querySelector(".window-maximize").click()');
    await checkMaximized(true);
    await cdp.evaluate('document.querySelector(".window-restore").click()');
    await checkMaximized(false);
  }
}

async function assertTitlebarFallback({ app, cdp, desktopPid }) {
  await assertTitlebar(cdp, "custom");
  assert.match(app.stderr, /模拟安装裁剪后失败/u);
  // 最小化后进程的 MainWindowHandle 可能指向其他窗口，先保存主窗口句柄。
  const hwnd = await windowsJson(`(Get-Process -Id ${desktopPid}).MainWindowHandle.ToInt64()`);
  assert.ok(hwnd);
  await cdp.evaluate('document.querySelector(".window-minimize").click()');
  const minimized = await windowsJson(`
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class CaptionTest {
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hwnd);
  [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr hwnd, int command);
}
'@
$handle = [IntPtr]${hwnd}
for ($i = 0; $i -lt 40 -and ![CaptionTest]::IsIconic($handle); $i++) {
  Start-Sleep -Milliseconds 50
}
$minimized = [CaptionTest]::IsIconic($handle)
if ($minimized) { [void][CaptionTest]::ShowWindowAsync($handle, 9) }
ConvertTo-Json -InputObject $minimized`);
  assert.equal(minimized, true);
  await twoFrames(cdp);
  await cdp.evaluate('setTimeout(() => document.querySelector(".window-close").click(), 0)');
  await until(() => exited(app), "web close button");
  assert.equal(app.child.exitCode, 0);
}

async function assertRadarResize(cdp) {
  async function measure(width, height) {
    await cdp.command("Emulation.setDeviceMetricsOverride", {
      width,
      height,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await twoFrames(cdp);
    return cdp.evaluate(`[".radar-ring", ".pulse"].map(selector => {
      const element = document.querySelector(selector);
      return [element.offsetWidth, element.offsetHeight];
    })`);
  }

  try {
    const initial = await measure(800, 540);
    const large = await measure(1920, 1009);
    const diameter = large[0][0];
    assert.equal(initial[0][0], 350);
    assert.ok(diameter > initial[0][0] * 1.5, "radar should grow with the window");
    assert.deepEqual(large, [
      [diameter, diameter],
      [diameter, diameter],
    ]);
    assert.deepEqual(await measure(800, 540), initial);
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
  }
}

async function assertSelection(cdp, row, pin = row) {
  const selected = await cdp.evaluate(`['.device-row', '.peers button'].map(selector =>
    [...document.querySelectorAll(selector)].flatMap((button, i) =>
      button.getAttribute("aria-pressed") === "true" ? [i] : []))`);
  assert.deepEqual(selected, row === undefined ? [[], []] : [[row], [pin]]);
}

async function chooseLanguage(cdp, language) {
  await cdp.evaluate(`(() => {
    const select = document.querySelector("#language");
    select.value = ${JSON.stringify(language)};
    select.dispatchEvent(new Event("change", { bubbles: true }));
  })()`);
  await twoFrames(cdp);
  assert.equal(await cdp.evaluate("document.documentElement.lang"), language);
}

async function assertLanguagePreference(cdp) {
  await toggleSettings(cdp, true);
  await chooseLanguage(cdp, "en");
  const refresh = async (expected) => {
    await reload(cdp, await cdp.evaluate("performance.timeOrigin"));
    await until(
      () => cdp.evaluate('!!document.querySelector(".settings-button")'),
      "settings button",
    );
    assert.equal(await cdp.evaluate('document.querySelector(".settings-button").title'), expected);
  };
  await refresh("Settings");
  await cdp.evaluate('localStorage.setItem("local-first.language", "unsupported")');
  await refresh("设置");
}

async function assertDeviceControls(cdp, snapshot) {
  const before = await readProbe(cdp);
  const platforms = Object.keys(platformLabels);
  const peers = Array.from({ length: 10 }, (_, i) => ({
    deviceId: `${"A".repeat(50)}${"ABCDEFGHIJ"[i]}A`,
    displayName: i < 2 ? "同名设备" : `测试设备 ${i + 1}`,
    platform: platforms[i] ?? "windows",
  }));
  let sequence = snapshot.sequence;
  const publish = async (devices) => {
    const next = { ...snapshot, sequence: ++sequence, peers: devices };
    await cdp.evaluate(
      `window.dispatchEvent(new CustomEvent("discovery-changed", {detail: ${JSON.stringify(next)}}))`,
    );
    await twoFrames(cdp);
  };
  const click = async (selector) => {
    await cdp.evaluate(`document.querySelector('${selector}').click()`);
    await twoFrames(cdp);
  };
  const checkSelection = (row, pin) => assertSelection(cdp, row, pin);

  await publish(peers);
  await assertRadarResize(cdp);
  const page = await readUi(cdp);
  assert.equal(page.count, peers.length);
  assert.deepEqual(page.rows, uiRows(peers));
  assert.deepEqual(page.pins, uiRows(peers.slice(0, 8)));
  const icons = await cdp.evaluate(`[".device-row", ".peers button"].map(selector =>
    [...document.querySelectorAll(selector)].slice(0, 6).map(button => {
      const icon = button.querySelector("svg.device-icon[aria-hidden=true]");
      const path = icon?.querySelector("path");
      return path?.getTotalLength() > 0 && path.getAttribute("d");
    }))`);
  for (const paths of icons) {
    assert.ok(paths.every(Boolean));
    assert.equal(new Set(paths).size, 6);
  }
  assert.deepEqual(icons[0], icons[1]);
  await checkSelection(0);
  await click(".peers button:nth-child(2)");
  await checkSelection(1);
  await click(".device-list li:nth-child(2) button");
  await checkSelection();
  await click(".device-list li:last-child button");
  await checkSelection(9, 1);
  assert.deepEqual((await readUi(cdp)).pins, uiRows(peers.slice(8)));
  const deviceFill = () =>
    cdp.evaluate('getComputedStyle(document.querySelector(".device-row .device-icon path")).fill');
  const lightFill = await deviceFill();
  assert.notEqual(lightFill, "none");
  await click('.titlebar [aria-label="设置"]');
  const settings = await cdp.evaluate(`({
    devicesHidden: !document.querySelector(".workbench").getClientRects().length,
    title: document.querySelector(".settings-page h1").textContent,
    themes: [...document.querySelectorAll('input[name="theme"]')].map(input => [input.value, input.checked]),
    language: document.querySelector("#language").value,
    disabled: document.querySelector("#language").disabled,
  })`);
  assert.deepEqual(settings, {
    devicesHidden: true,
    title: "设置",
    themes: [
      ["light", true],
      ["dark", false],
    ],
    language: "zh-CN",
    disabled: false,
  });
  await click('input[name="theme"][value="dark"] + .theme-card');
  await chooseLanguage(cdp, "en");
  assert.deepEqual(
    await cdp.evaluate(`[
    document.querySelector(".settings-page h1").textContent,
    document.querySelector("input:checked + .theme-card .theme-label").textContent,
    document.querySelector("label[for=language]").textContent,
    ...[...document.querySelectorAll(".titlebar button")].map(b => b.getAttribute("aria-label"))
  ]`),
    [
      "Settings",
      "Dark",
      "Language",
      "Transfers",
      "Settings",
      ...(titlebarMode === "dwm" ? [] : ["Minimize", "Maximize", "Close"]),
    ],
  );
  await click('[aria-label="Back"]');
  await checkSelection(9, 1);
  assert.equal(
    await cdp.evaluate('document.querySelector(".status").title'),
    "Discovering devices",
  );
  assert.equal(
    await cdp.evaluate(
      'document.querySelector(".device-row[aria-pressed=true]").textContent.includes("测试设备 10")',
    ),
    true,
  );
  await click('[aria-label="Settings"]');
  await chooseLanguage(cdp, "zh-CN");
  await pressKey(cdp, "Escape", 27);
  await twoFrames(cdp);
  assert.equal(await cdp.evaluate('document.activeElement.matches(".settings-button")'), true);
  assert.equal(await cdp.evaluate('document.querySelector(".workbench").hidden'), false);
  await checkSelection(9, 1);
  assert.notEqual(await deviceFill(), lightFill, "device icon follows the theme");
  await click('[aria-label="收起设备列表"]');
  assert.equal(await cdp.evaluate('document.querySelector("main").dataset.theme'), "dark");
  assert.equal((await readUi(cdp)).countVisible, false);
  await checkSelection(9, 1);
  await setTheme(cdp, "light");
  assert.equal((await readUi(cdp)).countVisible, false);
  await click('[aria-label="展开设备列表"]');
  assert.equal(await deviceFill(), lightFill);
  assert.equal(await cdp.evaluate('document.querySelector("main").dataset.theme'), "light");
  assert.equal((await readUi(cdp)).countVisible, true);
  await click('[aria-label="上一页"]');
  await checkSelection();
  assert.deepEqual((await readUi(cdp)).pins, page.pins);
  await click('[aria-label="下一页"]');
  await click(".peers button:last-child");
  await checkSelection(9, 1);
  await cdp.evaluate(`void (window.__selectedNodes = [
    document.querySelector(".device-row[aria-pressed=true]"),
    document.querySelector(".peers button[aria-pressed=true]")
  ])`);
  await publish(peers.slice(2));
  await checkSelection(7);
  assert.deepEqual((await readUi(cdp)).pins, uiRows(peers.slice(2)));
  assert.equal(
    await cdp.evaluate(`(() => {
    const [row, pin] = window.__selectedNodes;
    delete window.__selectedNodes;
    return row === document.querySelector(".device-list li:last-child button")
      && pin === document.querySelector(".peers button:last-child");
  })()`),
    true,
    "the selected device keeps both DOM nodes across pages",
  );
  await cdp.command("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape" });
  await twoFrames(cdp);
  await checkSelection();
  await click(".peers button");
  await publish(peers.slice(3));
  await checkSelection();
  const after = await readProbe(cdp);
  assert.deepEqual(after.requests, before.requests, "device controls run without IPC");
  assert.deepEqual(after.windowListenerChanges, before.windowListenerChanges);
}

async function assertStatusSnapshotRenders(cdp, snapshot, timeOrigin) {
  const message = "T04 状态测试";
  const failed = {
    ...snapshot,
    sequence: snapshot.sequence + 1,
    status: { kind: "failed", reason: { code: "noNetwork" }, message },
  };
  await cdp.evaluate(
    `window.dispatchEvent(new CustomEvent('discovery-changed', { detail: ${JSON.stringify(failed)} }))`,
  );
  const page = await rendered(cdp, timeOrigin, [], "发现失败");
  assertFailedPage(page, "无可用网络");
  await toggleSettings(cdp, true);
  await chooseLanguage(cdp, "en");
  assert.equal((await readUi(cdp)).alert, "No network available");
  await chooseLanguage(cdp, "zh-CN");
  await toggleSettings(cdp, false);
  assert.equal(page.name, snapshot.localName);
  console.log("injected status snapshot rendered", JSON.stringify({ failed, page }));
  await assertDeviceControls(cdp, { ...snapshot, sequence: failed.sequence });
}

async function assertDiscoveryReadFailure(cdp, initial) {
  const message = "T13 模拟设备快照读取失败";
  const { identifier } = await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false, ${JSON.stringify(message)})`,
  });
  let failed;
  try {
    await cdp.command("Page.reload");
    ({ page: failed } = await observePage(
      cdp,
      (page) => page.timeOrigin !== initial.timeOrigin && page.status === "读取失败",
      "readable discovery IPC failure",
    ));
    assert.ok(failed.alertVisible);
    assert.equal(failed.alert, "无法获取设备列表，请重试。");
    assert.equal(failed.message, "无法读取设备信息");
  } finally {
    await cdp.command("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
  await cdp.command("Page.reload");
  const { page } = await observePage(
    cdp,
    (page) => page.timeOrigin !== failed.timeOrigin && page.status === "发现中",
    "discovery IPC restored after reload",
  );
  assertHealthyEmpty(page, await readSnapshot(cdp));
  console.log("T13 discovery IPC read failure", JSON.stringify({ failed, restored: page }));
  return page;
}

function assertHealthyEmpty(page, snapshot) {
  assert.deepEqual(snapshot.status, { kind: "running" });
  assert.deepEqual(snapshot.peers, []);
  assert.deepEqual(page.rows, []);
  assert.deepEqual(page.pins, []);
  assert.equal(page.scanning, true);
  assert.equal(page.emptyList, "暂无在线设备");
  assert.equal(page.message, "暂未发现设备");
  assert.equal(page.status, "发现中");
  assert.equal(page.count, 0);
  assert.equal(page.emptyHint, "请在同一局域网的另一台设备上打开 Local First。");
  assert.equal(page.alertVisible, false);
  assert.equal(page.retryVisible, false);
}

function assertFailedPage(page, message, disabled = false) {
  assert.deepEqual(page.rows, []);
  assert.deepEqual(page.pins, []);
  assert.equal(page.count, null);
  assert.equal(page.scanning, false);
  assert.equal(page.emptyList, undefined);
  assert.equal(page.message, "无法启动设备发现");
  assert.equal(page.status, "发现失败");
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

async function assertFaultPersists(fixture, fault, firstFailed, timeOrigin, alert) {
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
  const disabledPage = await rendered(cdp, timeOrigin, [], "发现失败");
  assertFailedPage(disabledPage, alert, true);
  const delivered = await releaseRetry(cdp, held);
  const page = await rendered(cdp, timeOrigin, [], "发现失败");
  assertFailedPage(page, alert);
  assert.deepEqual(await readSnapshot(cdp), failed);
  await assertRetryEndpoints(fixture, 0, "fault persists");
  console.log("T05 persistent retry", JSON.stringify({ fault, starting, failed, delivered, page }));
  return failed;
}

async function peerSnapshot(peer) {
  peer.send("SNAPSHOT");
  return JSON.parse(await peer.waitFor("SNAPSHOT"));
}

async function peerFound(peer, after) {
  const { payload, observedAt } = await peer.waitForMessage("FOUND", 5000, after);
  const separator = payload.indexOf(" ");
  const unixMs = Number(payload.slice(0, separator));
  return { observedAt, unixMs, snapshot: JSON.parse(payload.slice(separator + 1)) };
}

async function assertFaultRetry(fixture, fault) {
  const { app, peer, cdp, port, debugPort, packets, marker, instanceId } = fixture;
  const sending = fault === "send";
  const expectedStatus = sending ? "发现中" : "发现失败";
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
  assert.equal(peerB.platform, "windows");

  let firstFound;
  const failedPeers = sending ? [rowOf(peerB)] : [];
  if (sending) {
    const [joinedPage, found] = await Promise.all([
      rendered(cdp, timeOrigin, [peerB]),
      peerFound(peer),
    ]);
    assert.deepEqual(found.snapshot.peers, [rowOf(originalA)]);
    assert.equal(joinedPage.name, originalA.displayName);
    firstFound = found.snapshot;
    await writeFile(marker, "", { flag: "wx" });
  }

  const failedPage = await rendered(cdp, timeOrigin, [], "发现失败");
  const firstFailed = await readSnapshot(cdp);
  const reason = {
    network: { code: "noNetwork" },
    bind: { code: "bind", port },
    send: { code: "announce" },
  }[fault];
  assert.deepEqual(firstFailed.status, { kind: "failed", reason, message: expectedMessage });
  assert.deepEqual(firstFailed.peers, failedPeers);
  assert.equal(failedPage.name, firstFailed.localName);
  console.log(
    "T05 first failure",
    JSON.stringify({ fault, url, peerRunningUnixMs, peerB, firstFailed, page: failedPage }),
  );
  const alert = expectedMessage.split("：")[0];
  assertFailedPage(failedPage, alert);
  const failed = await assertFaultPersists(fixture, fault, firstFailed, timeOrigin, alert);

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
  assert.equal(peerA.platform, "windows");
  if (originalA) assert.deepEqual(peerA, originalA);

  const [aSnapshot, bSnapshot] = await Promise.all([readSnapshot(cdp), peerSnapshot(peer)]);
  const starting = nextStarting(failed);
  const running = { ...starting, sequence: starting.sequence + 1, status: { kind: "running" } };
  const joined = { ...running, sequence: running.sequence + 1, peers: [rowOf(peerB)] };
  const recovery = await readProbe(cdp);
  assertRetryEvents(before, recovery, [starting, running, joined]);
  assert.ok([starting, running, joined].some((event) => isDeepStrictEqual(event, held.result)));
  assert.equal(requestsFor(recovery, "retry").length, requestsFor(before, "retry").length + 1);
  assert.deepEqual(aSnapshot, joined);
  assert.equal(a.page.timeOrigin, timeOrigin);
  assert.equal(a.page.name, peerA.displayName);
  assert.equal(a.page.name, failed.localName);
  assert.equal(a.page.status, "发现中");
  assert.equal(a.page.alertVisible, false);
  assert.equal(a.page.retryVisible, false);
  assert.equal(a.page.count, 1);
  assert.deepEqual(a.page.rows, uiRows([peerB]));
  assert.equal(bSnapshot.localName, peerB.displayName);
  assert.deepEqual(bSnapshot.status, { kind: "running" });
  assert.deepEqual(bSnapshot.peers, [rowOf(peerA)]);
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
  const peerP = testAnnouncement("T05 Peer");
  const before = await readProbe(cdp);
  await send(sender, port, { type: "announce", ...peerP });
  const peers = [peerB, rowOf(peerP)];
  const [withP, bWithP] = await Promise.all([rendered(cdp, timeOrigin, peers), peerFound(peer)]);
  assert.deepEqual(bWithP.snapshot.peers, [...bSnapshot.peers, rowOf(peerP)]);
  const added = { ...joined, sequence: joined.sequence + 1, peers };
  const whileHeld = await readProbe(cdp);
  assertRetryEvents(before, whileHeld, [added]);
  assert.ok(added.sequence > held.result.sequence);
  assert.equal(whileHeld.requests[held.index].callbackAt, undefined);

  const delivered = await releaseRetry(cdp, held);
  const after = await readUi(cdp);
  assert.deepEqual(after, withP, "late discovery_retry response keeps the newer two-row UI");
  await send(sender, port, goodbyeOf(peerP));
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

async function assertRetryCadence(cdp, timeOrigin, peerA, peerB, packets, task = "T05") {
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
    `${task} stable recovery`,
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

function launchDesktop(profile, debugPort, discoveryEnv = {}, variant = "debug-exe", pickFiles) {
  const desktopPath = variant === "release" ? releaseExecutable : executable;
  const dev = variant === "dev";
  const launchedAt = performance.now();
  let devCommand = "pnpm tauri dev";
  if (dev && devPort !== defaultDevPort) {
    const configPath = join(profile, "tauri-dev-port.json");
    writeFileSync(
      configPath,
      `${JSON.stringify({
        build: {
          devUrl,
          beforeDevCommand: `pnpm dev --port ${devPort}`,
        },
      })}\n`,
    );
    devCommand = `pnpm tauri dev --config ${configPath}`;
  }
  const desktopEnv = {
    [discoveryPort]: undefined,
    [faultDirectory]: undefined,
    [networkStateFile]: undefined,
    ...discoveryEnv,
    LOCAL_FIRST_IDENTITY_DIR: join(profile, "identity-a"),
    WEBVIEW2_USER_DATA_FOLDER: profile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-address=${loopback} --remote-debugging-port=${debugPort}`,
  };
  if (pickFiles === undefined) delete desktopEnv[testPickFilesEnv];
  else desktopEnv[testPickFilesEnv] = pickFiles;
  const app = launch(
    dev ? "cmd.exe" : desktopPath,
    dev ? ["/d", "/s", "/c", devCommand] : [],
    desktopEnv,
  );
  app.stdout = "";
  app.child.stdout.setEncoding("utf8").on("data", (chunk) => {
    app.stdout = (app.stdout + chunk).slice(-12_000);
  });
  return Object.assign(app, { launchedAt, desktopPath, owned: new Map() });
}

function stopDesktop(app) {
  return stopProcess(app, "A", () =>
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
  );
}

async function windowsJson(script) {
  const encoded = Buffer.from(
    `$ErrorActionPreference = 'Stop'\n[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n${script}`,
    "utf16le",
  ).toString("base64");
  const { stdout } = await exec(
    "powershell.exe",
    ["-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
    windowsOptions,
  );
  return JSON.parse(stdout);
}

const sameProcess = (a, b) => a?.pid === b.pid && a.created === b.created && a.path === b.path;

async function ownedProcesses(app) {
  const processes = await windowsJson(`
$processes = @(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,CreationDate,ExecutablePath | ForEach-Object {
  if ($_.CreationDate) { [pscustomobject]@{
    pid = $_.ProcessId
    parentPid = $_.ParentProcessId
    created = $_.CreationDate.ToUniversalTime().Ticks.ToString()
    path = $_.ExecutablePath
  } }
})
ConvertTo-Json -Compress -InputObject $processes`);
  if (!app.owned.size && !exited(app)) {
    const root = processes.find(({ pid }) => pid === app.child.pid);
    if (root) app.owned.set(root.pid, root);
  }
  const live = processes.filter((entry) => sameProcess(app.owned.get(entry.pid), entry));
  const seen = new Set(live.map(({ pid }) => pid));
  // Follow only live, identified ancestors. Older orphans can share a reused parent PID.
  for (const parent of live) {
    for (const entry of processes) {
      if (
        entry.parentPid === parent.pid &&
        entry.created >= parent.created &&
        !seen.has(entry.pid)
      ) {
        app.owned.set(entry.pid, entry);
        seen.add(entry.pid);
        live.push(entry);
      }
    }
  }
  app.live = live;
  return live;
}

const isDesktopProcess = (app, { path }) => path?.toLowerCase() === app.desktopPath.toLowerCase();

async function updateOwnedProcesses(processes, action) {
  const actions = [];
  // Encoded PowerShell commands share the Windows process command-line limit.
  const batchSize = 16;
  for (let offset = 0; offset < processes.length; offset += batchSize) {
    const batch = processes.slice(offset, offset + batchSize);
    const ids = Buffer.from(JSON.stringify(batch)).toString("base64");
    const result = await windowsJson(`
$targets = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('${ids}')) | ConvertFrom-Json
$actions = @(foreach ($target in $targets) {
  $process = Get-Process -Id $target.pid -ErrorAction SilentlyContinue
  if (!$process) { continue }
  try {
    # CIM timestamps have microsecond precision. Use the same process object to check and act.
    $ticks = $process.StartTime.ToUniversalTime().Ticks
    if ([Math]::Abs($ticks - [long]$target.created) -ge 10 -or $process.Path -ne $target.path) { continue }
    ${action === "close" ? "$changed = $process.CloseMainWindow()" : "$process.Kill(); $changed = $true"}
    [pscustomobject]@{pid = $target.pid; changed = $changed}
  } catch {
    if (!$process.HasExited) { throw }
  } finally {
    $process.Dispose()
  }
})
ConvertTo-Json -Compress -InputObject $actions`);
    actions.push(...result);
  }
  return actions;
}

async function stopAcceptanceDesktop(app, label = "A") {
  if (!app?.child.pid) return;
  let graceful;
  let failure;
  try {
    const live = await ownedProcesses(app);
    const native = app.desktop ?? live.find((entry) => isDesktopProcess(app, entry));
    if (native && live.some((entry) => sameProcess(native, entry))) {
      graceful = await updateOwnedProcesses([native], "close");
      assert.ok(graceful[0]?.changed, `close native ${label} window ${native.pid}`);
      await until(
        async () => {
          const current = await ownedProcesses(app);
          return !current.some((entry) => sameProcess(native, entry));
        },
        `native ${label} window exit`,
        4000,
      );
    }
  } catch (error) {
    failure = error;
  }
  let forced;
  try {
    try {
      await ownedProcesses(app);
    } catch (error) {
      failure ??= error;
    }
    forced = await updateOwnedProcesses(
      (app.live ?? []).filter(({ pid }) => pid !== app.child.pid).reverse(),
      "kill",
    );
  } finally {
    if (!exited(app)) {
      app.child.kill();
      await until(() => exited(app), `${label} launcher termination`, 4000);
    }
  }
  await until(
    async () => !(await ownedProcesses(app)).length,
    `owned ${label} process tree exit`,
    5000,
  );
  console.log(
    label === "A" ? "T07 desktop cleanup" : `T13 desktop ${label} cleanup`,
    JSON.stringify({
      launcherPid: app.child.pid,
      launcherExit: app.exit,
      ownedPids: [...app.owned.keys()],
      graceful,
      forced,
      remaining: [],
    }),
  );
  if (failure) throw failure;
}

async function discoveryThreads(pid) {
  assert.ok(Number.isSafeInteger(pid) && pid > 0);
  const script = `
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Runtime.InteropServices;

public static class DiscoveryThreadProbe {
    [DllImport("kernel32.dll")]
    public static extern IntPtr OpenThread(uint access, bool inherit, uint id);
    [DllImport("kernel32.dll")]
    public static extern int GetThreadDescription(IntPtr thread, out IntPtr description);
    [DllImport("kernel32.dll")]
    public static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")]
    public static extern IntPtr LocalFree(IntPtr memory);
}
'@
foreach ($thread in (Get-Process -Id ${pid}).Threads) {
  $handle = [DiscoveryThreadProbe]::OpenThread(0x0800, $false, $thread.Id)
  if ($handle -eq [IntPtr]::Zero) { continue }
  $description = [IntPtr]::Zero
  try {
    if ([DiscoveryThreadProbe]::GetThreadDescription($handle, [ref]$description) -ge 0) {
      $name = [Runtime.InteropServices.Marshal]::PtrToStringUni($description)
      if ($name -in @('local-first-network-monitor', 'local-first-discovery')) {
        '{0} {1}' -f $name, $thread.Id
      }
    }
  } finally {
    if ($description -ne [IntPtr]::Zero) { [void][DiscoveryThreadProbe]::LocalFree($description) }
    [void][DiscoveryThreadProbe]::CloseHandle($handle)
  }
}
`;
  const { stdout } = await exec(
    "powershell.exe",
    [
      "-NoProfile",
      "-NonInteractive",
      "-EncodedCommand",
      Buffer.from(script, "utf16le").toString("base64"),
    ],
    windowsOptions,
  );
  const threads = stdout
    .trim()
    .split(/\r?\n/u)
    .map((line) => line.split(" "));
  const ids = (name) => threads.filter(([label]) => label === name).map(([, id]) => Number(id));
  return {
    monitor: ids("local-first-network-monitor"),
    discovery: ids("local-first-discovery"),
  };
}

async function removeProfile(profile, temp, prefix) {
  const path = await realpath(profile);
  assert.equal(dirname(path), temp);
  assert.ok(basename(path).startsWith(prefix));
  await rm(path, { recursive: true, force: true, maxRetries: 4, retryDelay: 150 });
}

async function replaceNetworkState(path, sample) {
  const temporary = `${path}.tmp`;
  await writeFile(temporary, `${sample}\n`);
  const changeAt = performance.now();
  await rename(temporary, path);
  return changeAt;
}

async function withDiscoveryFixture(
  peerExe,
  verify,
  {
    fault,
    recovery = false,
    acceptance,
    sameIdentity = false,
    pick,
    receive = false,
    titlebar,
  } = {},
) {
  if (acceptance) {
    const vite = await tcpListeners(devPort);
    console.log(`T07 TCP ${devPort} before launch`, JSON.stringify(vite));
    if (acceptance !== "debug-exe") assert.deepEqual(vite, [], `TCP ${devPort} already occupied`);
  }
  const debugPort = await freeDebugPort();
  const temp = await realpath(tmpdir());
  const task = acceptance ? "t07" : recovery ? "t06" : fault ? "t05" : "t04";
  const prefix = `local-first-${task}-`;
  const profile = await mkdtemp(join(temp, prefix));
  const observers = [];
  const sender = createSocket("udp4");
  const peers = new Set();
  let app;
  let port;
  let cdp;
  let failure;
  const cleanupErrors = [];
  const peerDir = (peerPort) =>
    join(profile, sameIdentity ? "identity-a" : `identity-b-${peerPort}`);
  function launchFixturePeer(peerPort) {
    const peer = launchPeer(resolve(peerExe), peerPort, peerDir(peerPort));
    peers.add(peer);
    return peer;
  }
  async function observeNetwork() {
    const observer = createSocket({ type: "udp4", reuseAddr: true });
    observers.push(observer);
    const port = await bind(observer, "0.0.0.0");
    const goodbyes = [];
    const packets = recordAnnouncements(observer, port, goodbyes);
    observer.addMembership(group, loopback);
    return { port, packets, goodbyes };
  }
  try {
    const network = await observeNetwork();
    const { packets, goodbyes } = network;
    port = network.port;
    const newNetwork = recovery ? await observeNetwork() : undefined;
    await bind(sender, loopback);
    sender.setMulticastInterface(loopback);
    sender.setMulticastLoopback(true);
    sender.setMulticastTTL(1);

    const faults = join(profile, "faults");
    const marker = fault ? join(faults, fault) : undefined;
    if (marker || recovery) {
      await mkdir(faults);
      if (marker && fault !== "send") await writeFile(marker, "", { flag: "wx" });
    }
    const statePath = recovery ? join(profile, "network-state") : undefined;
    if (statePath) await replaceNetworkState(statePath, `online ${port} 0`);
    let pickFiles;
    let zeroPath;
    if (pick === "cancel") pickFiles = "[]";
    if (pick === "files" || pick === "no-port") {
      const samplePath = join(profile, "样本.bin");
      zeroPath = join(profile, "空.txt");
      await writeFile(samplePath, Buffer.from(Array.from({ length: 65539 }, (_, i) => i % 251)));
      await writeFile(zeroPath, Buffer.alloc(0));
      pickFiles = JSON.stringify([samplePath, zeroPath]);
    }
    if (pick === "folder") {
      const samplePath = join(profile, "样本.bin");
      const folderPath = join(profile, "资料");
      await writeFile(samplePath, Buffer.from(Array.from({ length: 65539 }, (_, i) => i % 251)));
      await mkdir(folderPath);
      pickFiles = JSON.stringify([samplePath, folderPath]);
    }
    if (pick === "cancel-transfer") {
      const samplePath = join(profile, "发送.bin");
      await writeFile(samplePath, Buffer.alloc(65536, 7));
      pickFiles = JSON.stringify([samplePath]);
    }
    const downloads = receive ? join(profile, "downloads") : undefined;
    if (downloads) {
      await mkdir(downloads);
      await writeFile(join(downloads, "样本.bin"), Buffer.from("old0"));
      await writeFile(join(downloads, "样本 (1).bin"), Buffer.from("old1"));
    }
    app = launchDesktop(
      profile,
      debugPort,
      {
        ...(titlebar ? { [titlebarEnv]: titlebar } : {}),
        [discoveryPort]: String(port),
        [faultDirectory]: marker || recovery ? faults : undefined,
        [networkStateFile]: statePath,
        LOCAL_FIRST_DOWNLOAD_DIR: downloads,
      },
      acceptance,
      pickFiles,
    );
    const startPeer = () => launchFixturePeer(port);
    const peer = startPeer();
    const waiting = await peer.waitForMessage("WAITING");
    const instanceId = waiting.payload;
    assert.match(instanceId, uuid);
    const pid = app.child.pid;
    assert.notEqual(pid, peer.child.pid);
    console.log(
      "launch",
      JSON.stringify({
        fault,
        variant: acceptance,
        aPid: pid,
        bPid: peer.child.pid,
        udpPort: port,
        debugPort,
        profile,
        marker,
        bInstanceId: instanceId,
      }),
    );
    let desktopDeadline;
    let desktopPid = pid;
    if (acceptance) {
      desktopDeadline = app.launchedAt + (acceptance === "dev" ? 300_000 : 30_000);
      let nextProcessCheck = 0;
      cdp = await attach(app, debugPort, {
        timeout: Math.max(0, desktopDeadline - performance.now()),
        origin: acceptance === "release" ? releaseOrigin : devUrl,
        inspect: async () => {
          if (performance.now() < nextProcessCheck) return;
          await ownedProcesses(app);
          nextProcessCheck = performance.now() + 500;
        },
      });
      const owned = await ownedProcesses(app);
      const desktops = owned.filter((entry) => isDesktopProcess(app, entry));
      assert.equal(desktops.length, 1, `native A in launcher ${pid} tree: ${app.desktopPath}`);
      [app.desktop] = desktops;
      desktopPid = app.desktop.pid;
    } else {
      cdp = await attach(app, debugPort);
    }
    const aPort = await transferPortOf(desktopPid);
    const cPorts = new Map();
    const listenPorts = new Map();
    let recoveryFixture;
    if (newNetwork) {
      assert.notEqual(newNetwork.port, port);
      const newPeer = launchFixturePeer(newNetwork.port);
      const newInstanceId = await newPeer.waitFor("WAITING");
      assert.match(newInstanceId, uuid);
      assert.notEqual(newInstanceId, instanceId);
      assert.ok(![pid, peer.child.pid].includes(newPeer.child.pid));
      recoveryFixture = {
        newNetwork,
        newPeer,
        newInstanceId,
        statePath,
        bindMarker: join(faults, "bind"),
        temp,
      };
      console.log(
        "T06 second peer waiting",
        JSON.stringify({ pid: newPeer.child.pid, newPort: newNetwork.port, newInstanceId }),
      );
    }
    await verify({
      app,
      peer,
      cdp,
      port,
      debugPort,
      packets,
      goodbyes,
      sender,
      marker,
      instanceId,
      recoveryFixture,
      desktopPid,
      desktopDeadline,
      startPeer,
      waiting,
      aPort,
      cPorts,
      listenPorts,
      downloads,
      zeroPath: pick === "files" ? zeroPath : undefined,
    });
    await access(join(profile, "identity-a", "ed25519.pk8"));
    const peerInstances = new Set([...peers].map((entry) => entry.instanceId).filter(Boolean));
    for (const { port, packets, goodbyes } of newNetwork ? [network, newNetwork] : [network]) {
      await access(join(peerDir(port), "ed25519.pk8"));
      for (const { wire } of packets) {
        const msg = JSON.parse(wire);
        if (listenPorts.has(msg.instanceId)) {
          assert.equal(msg.transferPort, listenPorts.get(msg.instanceId));
        } else if (peerInstances.has(msg.instanceId)) {
          assert.equal(Object.hasOwn(msg, "transferPort"), false);
        } else {
          assert.equal(msg.transferPort, cPorts.get(msg.instanceId) ?? aPort);
        }
      }
      for (const { wire } of goodbyes) {
        assert.equal(Object.hasOwn(JSON.parse(wire), "transferPort"), false);
      }
    }
  } catch (error) {
    failure = error;
  } finally {
    cdp?.close();
    const results = await Promise.allSettled([
      acceptance ? stopAcceptanceDesktop(app) : stopDesktop(app),
      ...[...peers].map((peer) =>
        stopProcess(peer, `B ${peer.child.pid}`, () => peer.send("STOP")),
      ),
      ...observers.map(closeSocket),
      closeSocket(sender),
    ]);
    cleanupErrors.push(
      ...results.filter(({ status }) => status === "rejected").map(({ reason }) => reason),
    );
    let profileRemoved = false;
    try {
      await removeProfile(profile, temp, prefix);
      profileRemoved = true;
    } catch (error) {
      cleanupErrors.push(error);
    }
    if (acceptance) {
      if (app)
        console.log(
          "T07 launcher output",
          JSON.stringify({ stdout: app.stdout, stderr: app.stderr }),
        );
      try {
        const vite = await tcpListeners(devPort);
        const cdpListeners = await tcpListeners(debugPort);
        const udp = await netstat("udp");
        const peerExits = [...peers].map((peer) => ({ pid: peer.child.pid, exit: peer.exit }));
        const udpOwners = [process.pid, app?.desktop?.pid, ...peerExits.map(({ pid }) => pid)];
        const udpEndpointsLeft = udpOwners
          .filter(Boolean)
          .flatMap((pid) => udpEndpoints(udp, pid, port));
        console.log(
          "T07 fixture cleanup",
          JSON.stringify({
            vite,
            cdpListeners,
            udpEndpointsLeft,
            observerPid: process.pid,
            peerExits,
            profile,
            profileRemoved,
          }),
        );
        assert.deepEqual(cdpListeners, [], "CDP still listening after cleanup");
        assert.deepEqual(udpEndpointsLeft, [], "fixture UDP endpoints after cleanup");
        assert.ok(
          peerExits.every(({ exit }) => exit),
          "B process still running after cleanup",
        );
        if (acceptance !== "debug-exe") assert.deepEqual(vite, [], `TCP ${devPort} after cleanup`);
      } catch (error) {
        cleanupErrors.push(error);
      }
    }
  }
  if (cleanupErrors.length) {
    const cleanupError = new AggregateError(cleanupErrors, "fixture cleanup failed");
    if (!failure) throw cleanupError;
    console.error(cleanupError);
  }
  if (failure) throw failure;
}

async function assertProductionMonitor(temp) {
  const debugPort = await freeDebugPort();
  const prefix = "local-first-t06-native-";
  const profile = await mkdtemp(join(temp, prefix));
  let app;
  let cdp;
  try {
    app = launchDesktop(profile, debugPort);
    cdp = await attach(app, debugPort);
    const { page, snapshot } = await until(async () => {
      const page = await readUi(cdp);
      if (page.status !== "发现中" && page.status !== "发现失败") return;
      const snapshot = await readSnapshot(cdp);
      return snapshot.status.kind !== "starting" && { page, snapshot };
    }, "production discovery snapshot");
    assert.equal(new URL(await cdp.evaluate("location.href")).origin, devUrl);
    assert.equal(page.name, snapshot.localName);
    const pid = app.child.pid;
    await assertDesktopAndLoopback(pid, debugPort);
    await transferPortOf(pid, "0.0.0.0");
    const threads = await discoveryThreads(pid);
    assert.equal(threads.monitor.length, 1);
    const endpoints = udpEndpoints(await netstat("udp"), pid, 45678);
    assert.equal(endpoints.length, snapshot.status.kind === "running" ? 1 : 0);
    console.log(
      "T06 production startup",
      JSON.stringify({ pid, debugPort, profile, page, snapshot, threads, endpoints }),
    );
  } finally {
    cdp?.close();
    try {
      await stopDesktop(app);
    } finally {
      await removeProfile(profile, temp, prefix);
    }
  }
}

async function peerLastSeen(peer, deviceId) {
  const requestedAt = performance.now();
  peer.send(`LAST_SEEN ${deviceId}`);
  const { observedAt, payload } = await peer.waitForMessage("SEEN");
  const { lastSeenUs } = JSON.parse(payload);
  assert.ok(lastSeenUs === null || Number.isSafeInteger(lastSeenUs));
  return { lastSeenUs, observedAt, probeMs: observedAt - requestedAt };
}

async function waitForPeerExpiry(peer, seen, after) {
  assert.notEqual(seen.lastSeenUs, null);
  const { payload, observedAt } = await peer.waitForMessage("EMPTY_AT", 14_000, after);
  const emptyAtUs = Number(payload);
  const snapshot = await peerSnapshot(peer);
  assert.deepEqual(snapshot.status, { kind: "running" });
  assert.deepEqual(snapshot.peers, []);
  const elapsedMs = (emptyAtUs - seen.lastSeenUs) / 1000;
  assert.ok(elapsedMs >= 12_000 && elapsedMs <= 13_000, `B expiry ${elapsedMs} ms`);
  return { seen, emptyAtUs, observedAt, elapsedMs, snapshot };
}

async function readRecoveryBaseline(cdp) {
  const snapshot = await readSnapshot(cdp);
  return { snapshot, probe: await readProbe(cdp) };
}

async function assertRecoveryEvents(
  { cdp, timeOrigin, listenerId, originalA },
  before,
  events,
  retries = 0,
) {
  const snapshot = await readSnapshot(cdp);
  const page = await readUi(cdp);
  const probe = await readProbe(cdp);
  assert.equal(page.timeOrigin, timeOrigin);
  assert.equal(snapshot.localName, originalA.displayName);
  assertRetryEvents(before.probe, probe, events);
  assert.ok(
    events.every((event, index) => event.sequence === before.snapshot.sequence + index + 1),
  );
  assert.deepEqual(snapshot, events.at(-1) ?? before.snapshot);
  assert.deepEqual(probe.activeIds, [listenerId]);
  assert.deepEqual(probe.windowListenerChanges, before.probe.windowListenerChanges);
  assert.deepEqual(probe.dispatchIds, []);
  assert.deepEqual(requestsFor(probe, "listen"), []);
  assert.deepEqual(requestsFor(probe, "unlisten"), []);
  assert.equal(
    requestsFor(probe, "retry").length - requestsFor(before.probe, "retry").length,
    retries,
  );
  return {
    snapshot,
    page,
    listenerId,
    retries,
    dispatches: events.length,
    callbacks: events.length,
  };
}

async function waitForClearingSnapshots({ cdp, port }, before) {
  const starting = nextStarting(before.snapshot);
  const running = { ...starting, sequence: starting.sequence + 1, status: { kind: "running" } };
  const offset = before.probe.windowDispatches.length;
  const probe = await until(
    async () => {
      const current = await readProbe(cdp);
      return current.windowDispatches.length >= offset + 2 && current;
    },
    `waiting for recovery clearing snapshot (old UDP ${port}, sequence ${before.snapshot.sequence})`,
    4000,
  );
  assert.deepEqual(probe.windowDispatches.slice(offset, offset + 2), [starting, running]);
  return [starting, running];
}

function announcedAfter(packets, instanceId, after) {
  return packets.find(
    ({ receivedAt, device }) => receivedAt >= after && device.instanceId === instanceId,
  );
}

async function firstRecoveryAnnouncement({ originalA, newNetwork }, changeAt, limit = 2800) {
  const first = await until(
    () => announcedAfter(newNetwork.packets, originalA.instanceId, changeAt),
    `A recovery announcement on UDP ${newNetwork.port}`,
    limit,
  );
  assert.deepEqual(first.device, originalA);
  const firstMs = first.receivedAt - changeAt;
  assert.ok(firstMs >= 0 && firstMs <= limit, `A first recovery announcement ${firstMs} ms`);
  return first;
}

async function confirmRecovery(
  ctx,
  { stage, before, clearing, changeAt, first, bReadyAt, previousSeen, retries },
) {
  const { cdp, timeOrigin, newPeer, peerB, originalA } = ctx;
  const [a, b] = await Promise.all([
    rendered(cdp, timeOrigin, [peerB]).then((page) => ({ page, observedAt: performance.now() })),
    previousSeen === undefined
      ? peerFound(newPeer, changeAt)
      : until(
          async () => {
            const current = await peerLastSeen(newPeer, originalA.deviceId);
            return current.lastSeenUs !== null && current.lastSeenUs > previousSeen && current;
          },
          "B sees the new A announcement",
          5000,
        ),
  ]);
  const [starting, running] = clearing;
  const joined = { ...running, sequence: running.sequence + 1, peers: [rowOf(peerB)] };
  const proof = await assertRecoveryEvents(ctx, before, [starting, running, joined], retries);
  assert.deepEqual(proof.snapshot.peers, [rowOf(peerB)]);
  assert.deepEqual(a.page.rows, uiRows([peerB]));
  assert.equal(a.page.count, 1);
  assert.equal(a.page.alertVisible, false);
  assert.equal(a.page.retryVisible, false);
  const bSnapshot = await peerSnapshot(newPeer);
  assert.deepEqual(b.snapshot ?? bSnapshot, bSnapshot);
  assert.deepEqual(bSnapshot.status, { kind: "running" });
  assert.deepEqual(bSnapshot.peers, [rowOf(originalA)]);
  const readyAt = Math.max(first.receivedAt, bReadyAt);
  const aMs = Math.max(0, a.observedAt - readyAt);
  const bMs = Math.max(0, b.observedAt - readyAt);
  assert.ok(aMs <= 5000 && bMs <= 5000, `A <- B ${aMs} ms, B <- A ${bMs} ms`);
  console.log(
    "T06 bidirectional recovery",
    JSON.stringify({
      stage,
      changeAt,
      firstA: first.receivedAt,
      bReadyAt,
      readyAt,
      aFoundAt: a.observedAt,
      bFoundAt: b.observedAt,
      firstMs: first.receivedAt - changeAt,
      aMs,
      bMs,
      previousSeen,
      b,
      bSnapshot,
      clearing,
      ...proof,
    }),
  );
}

async function assertRecoveryResources({ app, port, newNetwork }, stage, online, monitorId) {
  const pid = app.child.pid;
  requireRunning(app, "A");
  const [threads, entries] = await Promise.all([discoveryThreads(pid), netstat("udp")]);
  const old = udpEndpoints(entries, pid, port);
  const current = udpEndpoints(entries, pid, newNetwork.port);
  assert.equal(threads.monitor.length, 1);
  if (monitorId !== undefined) assert.deepEqual(threads.monitor, [monitorId]);
  assert.equal(threads.discovery.length, Number(online));
  assert.equal(current.length, Number(online));
  assert.deepEqual(old, []);
  console.log(
    "T06 resources",
    JSON.stringify({ stage, pid, oldPort: port, newPort: newNetwork.port, threads, old, current }),
  );
  return threads.monitor[0];
}

async function takeNetworkOffline(ctx, stage, wake, monitorId) {
  const { cdp, statePath, timeOrigin } = ctx;
  const before = await readRecoveryBaseline(cdp);
  const changeAt = await replaceNetworkState(statePath, `offline ${wake}`);
  const offline = {
    ...nextStarting(before.snapshot),
    status: { kind: "failed", reason: { code: "noNetwork" }, message: "无可用网络" },
  };
  const page = await rendered(cdp, timeOrigin, [], "发现失败");
  assertFailedPage(page, offline.status.message);
  const proof = await assertRecoveryEvents(ctx, before, [offline]);
  console.log("T06 offline", JSON.stringify({ stage, changeAt, ...proof }));
  await assertRecoveryResources(ctx, stage, false, monitorId);
  return changeAt;
}

async function recoverOnline(
  ctx,
  { stage, wake, bReadyAt, previousSeen, before, previousAnnouncement },
) {
  before ??= await readRecoveryBaseline(ctx.cdp);
  const changeAt = await replaceNetworkState(
    ctx.statePath,
    `online ${ctx.newNetwork.port} ${wake}`,
  );
  const clearing = await waitForClearingSnapshots(ctx, before);
  const first = await firstRecoveryAnnouncement(ctx, changeAt);
  if (previousAnnouncement) {
    const gapMs = first.receivedAt - previousAnnouncement.receivedAt;
    assert.ok(gapMs <= 2800, `wake first announcement ${gapMs} ms after prior announcement`);
    console.log(
      "T06 wake packet timing",
      JSON.stringify({
        previousAnnouncement: previousAnnouncement.receivedAt,
        changeAt,
        firstA: first.receivedAt,
        gapMs,
      }),
    );
  }
  await confirmRecovery(ctx, { stage, before, clearing, changeAt, first, bReadyAt, previousSeen });
}

async function assertRecoveryRetry(ctx, bReadyAt, monitorId) {
  const { cdp, timeOrigin, statePath, newNetwork, newPeer, bindMarker, originalA } = ctx;
  const changeOfflineAt = await takeNetworkOffline(ctx, "before bind failure", 1, monitorId);
  const seen = await peerLastSeen(newPeer, originalA.deviceId);
  await writeFile(bindMarker, "", { flag: "wx" });
  const before = await readRecoveryBaseline(cdp);
  const changeAt = await replaceNetworkState(statePath, `online ${newNetwork.port} 1`);
  const starting = nextStarting(before.snapshot);
  const alert = `无法绑定设备发现端口 ${newNetwork.port}`;
  const failed = {
    ...starting,
    sequence: starting.sequence + 1,
    status: {
      kind: "failed",
      reason: { code: "bind", port: newNetwork.port },
      message: `${alert}：T05 注入 bind (AddrInUse)`,
    },
  };
  await until(async () => (await readUi(cdp)).alert === alert, "automatic bind failure", 4000);
  const automatic = await assertRecoveryEvents(ctx, before, [starting, failed]);
  assertFailedPage(automatic.page, alert);
  assert.deepEqual(automatic.page.rows, []);
  console.log("T06 automatic bind failure", JSON.stringify({ changeAt, starting, ...automatic }));
  await assertRecoveryResources(ctx, "automatic bind failure", false, monitorId);

  const failedBefore = await readRecoveryBaseline(cdp);
  const persistentStarting = nextStarting(failed);
  const persistentFailure = { ...failed, sequence: persistentStarting.sequence + 1 };
  const { held } = await holdRetry(cdp, 1);
  assert.deepEqual(held.result, persistentFailure);
  assertFailedPage(await rendered(cdp, timeOrigin, [], "发现失败"), alert, true);
  const delivered = await releaseRetry(cdp, held);
  const persistent = await assertRecoveryEvents(
    ctx,
    failedBefore,
    [persistentStarting, persistentFailure],
    1,
  );
  assertFailedPage(persistent.page, alert);
  console.log("T06 persistent bind failure", JSON.stringify({ ...persistent, delivered }));

  const stableBefore = await readRecoveryBaseline(cdp);
  await rm(bindMarker);
  const [expiry] = await Promise.all([
    waitForPeerExpiry(newPeer, seen, changeOfflineAt),
    sleep(4250),
  ]);
  const stable = await assertRecoveryEvents(ctx, stableBefore, []);
  assertFailedPage(stable.page, alert);
  console.log("T06 cleared fault with unchanged sample", JSON.stringify({ ...stable, expiry }));

  const manualBefore = await readRecoveryBaseline(cdp);
  const clickedAt = performance.now();
  const { held: manual } = await holdRetry(cdp, 8);
  const clearing = await waitForClearingSnapshots(ctx, manualBefore);
  assert.ok(clearing.some((snapshot) => isDeepStrictEqual(snapshot, manual.result)));
  const first = await firstRecoveryAnnouncement(ctx, clickedAt, 2000);
  const reply = await releaseRetry(cdp, manual);
  await confirmRecovery(ctx, {
    stage: "manual retry (eight clicks)",
    before: manualBefore,
    clearing,
    changeAt: clickedAt,
    first,
    bReadyAt,
    retries: 1,
  });
  console.log("T06 manual retry command", JSON.stringify(reply));
  await assertRecoveryResources(ctx, "manual retry", true, monitorId);
}

async function assertNetworkRecovery(fixture) {
  const { app, cdp, peer, port, packets, goodbyes, debugPort, instanceId, recoveryFixture } =
    fixture;
  const { newNetwork, newPeer, newInstanceId, statePath, temp } = recoveryFixture;
  const pid = app.child.pid;
  const initial = await until(async () => {
    const page = await readUi(cdp);
    return page.status === "发现中" && page;
  }, "A running before network recovery");
  assert.equal(new URL(await cdp.evaluate("location.href")).origin, devUrl);
  const { device: originalA } = await until(() => packets[0], "A initial UDP announcement");
  assert.equal(initial.name, originalA.displayName);
  assert.equal(initial.count, 0);
  assert.ok(![instanceId, newInstanceId].includes(originalA.instanceId));
  await assertDesktopAndLoopback(pid, debugPort);
  await assertSingleEndpoint(pid, port);
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: ` (${installProbe.toString()})(false)`,
  });
  const timeOrigin = await reload(cdp, initial.timeOrigin);
  await rendered(cdp, timeOrigin, []);
  const { id: listenerId } = assertWindowListener(await readProbe(cdp));

  peer.send("GO");
  const { device: peerB0 } = await until(
    () => announcedAfter(packets, instanceId, 0),
    "B0 initial UDP announcement",
  );
  const [joinedPage, b0Found] = await Promise.all([
    rendered(cdp, timeOrigin, [peerB0]),
    peerFound(peer),
  ]);
  assert.deepEqual(b0Found.snapshot.peers, [rowOf(originalA)]);
  peer.send("WATCH");
  await peer.waitFor("WATCHING");

  const ctx = { ...fixture, ...recoveryFixture, timeOrigin, listenerId, originalA };
  const beforeSwitch = await readRecoveryBaseline(cdp);
  assert.deepEqual(beforeSwitch.snapshot.peers, [rowOf(peerB0)]);
  console.log(
    "T06 old network joined",
    JSON.stringify({
      pid,
      port,
      originalA,
      peerB0,
      b0Found,
      sequence: beforeSwitch.snapshot.sequence,
      page: joinedPage,
      listenerId,
    }),
  );
  const switchAt = await replaceNetworkState(statePath, `online ${newNetwork.port} 0`);
  const clearing = await waitForClearingSnapshots(ctx, beforeSwitch);
  const empty = await rendered(cdp, timeOrigin, []);
  assertHealthyEmpty(empty, await readSnapshot(cdp));
  const first = await firstRecoveryAnnouncement(ctx, switchAt);
  const oldSeen = await peerLastSeen(peer, originalA.deviceId);
  console.log(
    "T06 network switch clear",
    JSON.stringify({ switchAt, firstA: first.receivedAt, oldSeen, clearing, page: empty }),
  );

  newPeer.send("GO");
  const firstB = await until(
    () => announcedAfter(newNetwork.packets, newInstanceId, switchAt),
    "B1 initial UDP announcement",
  );
  const bReadyAt = firstB.receivedAt;
  ctx.peerB = firstB.device;
  await confirmRecovery(ctx, {
    stage: "switch",
    before: beforeSwitch,
    clearing,
    changeAt: switchAt,
    first,
    bReadyAt,
  });
  const monitorId = await assertRecoveryResources(ctx, "switch", true);
  const oldExpiry = await waitForPeerExpiry(peer, oldSeen, switchAt);
  const afterExpiryA = announcedAfter(packets, originalA.instanceId, oldExpiry.observedAt);
  const oldGoodbyes = goodbyes.filter(({ instanceId }) => instanceId === originalA.instanceId);
  const oldLastPacket = packets
    .filter(({ device }) => device.instanceId === originalA.instanceId)
    .at(-1);
  assert.equal(afterExpiryA, undefined);
  assert.deepEqual(oldGoodbyes, []);
  assert.ok(
    announcedAfter(packets, instanceId, switchAt),
    "B0 continued multicast on the old network",
  );
  console.log(
    "T06 old network expiry",
    JSON.stringify({
      ...oldExpiry,
      oldLastPacket,
      observerMs: oldExpiry.observedAt - oldLastPacket.receivedAt,
      oldGoodbyes: oldGoodbyes.length,
      laterAAnnouncements: 0,
    }),
  );

  newPeer.send("WATCH");
  await newPeer.waitFor("WATCHING");
  const offlineAt = await takeNetworkOffline(ctx, "disconnect", 0, monitorId);
  const disconnectedSeen = await peerLastSeen(newPeer, originalA.deviceId);
  const disconnected = await waitForPeerExpiry(newPeer, disconnectedSeen, offlineAt);
  console.log("T06 disconnected peer expiry", JSON.stringify(disconnected));
  await recoverOnline(ctx, { stage: "reconnect", wake: 0, bReadyAt });
  await assertRecoveryResources(ctx, "reconnect", true, monitorId);

  const beforeWake = await readRecoveryBaseline(cdp);
  const wakeBaseline = await peerLastSeen(newPeer, originalA.deviceId);
  assert.notEqual(wakeBaseline.lastSeenUs, null);
  const watchAt = performance.now();
  const previousAnnouncement = await until(
    () => announcedAfter(newNetwork.packets, originalA.instanceId, watchAt),
    "A periodic announcement before wake",
    5000,
  );
  const beforeWakeSeen = await until(
    async () => {
      const seen = await peerLastSeen(newPeer, originalA.deviceId);
      return seen.lastSeenUs > wakeBaseline.lastSeenUs && seen;
    },
    "B1 receives the announcement before wake",
    500,
  );
  await recoverOnline(ctx, {
    stage: "same network wake",
    wake: 1,
    bReadyAt,
    previousSeen: beforeWakeSeen.lastSeenUs,
    before: beforeWake,
    previousAnnouncement,
  });
  const afterWake = await readProbe(cdp);
  await sleep(4250);
  const settledWake = await readProbe(cdp);
  assertRetryEvents(afterWake, settledWake, []);
  assert.equal(
    requestsFor(settledWake, "retry").length,
    requestsFor(beforeWake.probe, "retry").length,
  );
  assert.equal(
    settledWake.windowDispatches
      .slice(beforeWake.probe.windowDispatches.length)
      .filter(({ status }) => status.kind === "starting").length,
    1,
  );
  console.log(
    "T06 stable wake sample",
    JSON.stringify({ beforeWakeSeen, starting: 1, retries: 0, listenerId }),
  );
  await assertRecoveryResources(ctx, "wake", true, monitorId);

  await assertRecoveryRetry(ctx, bReadyAt, monitorId);
  for (let round = 1; round <= 3; round += 1) {
    await takeNetworkOffline(ctx, `resource round ${round} offline`, 1, monitorId);
    const seen = await peerLastSeen(newPeer, originalA.deviceId);
    assert.notEqual(seen.lastSeenUs, null);
    await recoverOnline(ctx, {
      stage: `resource round ${round} online`,
      wake: 1,
      bReadyAt,
      previousSeen: seen.lastSeenUs,
    });
    await assertRecoveryResources(ctx, `resource round ${round} online`, true, monitorId);
  }

  const stableB = await peerSnapshot(newPeer);
  assert.deepEqual(stableB.peers, [rowOf(originalA)]);
  await assertRetryCadence(cdp, timeOrigin, originalA, ctx.peerB, newNetwork.packets, "T06");
  assert.deepEqual(await peerSnapshot(newPeer), stableB);
  assert.deepEqual((await readProbe(cdp)).activeIds, [listenerId]);
  assert.equal(app.child.pid, pid);

  cdp.close();
  const stoppingAt = performance.now();
  await stopDesktop(app);
  const goodbye = await until(
    () => newNetwork.goodbyes.find(({ instanceId }) => instanceId === originalA.instanceId),
    "A goodbye on its current network",
    2000,
  );
  assert.ok(goodbye.receivedAt >= stoppingAt);
  assert.equal(goodbye.deviceId, originalA.deviceId);
  assert.equal(
    newNetwork.goodbyes.filter(({ instanceId }) => instanceId === originalA.instanceId).length,
    1,
  );
  assert.deepEqual(udpEndpoints(await netstat("udp"), pid, newNetwork.port), []);
  console.log(
    "T06 normal exit after recovery",
    JSON.stringify({ pid, monitorId, stoppingAt, goodbye }),
  );
  await assertProductionMonitor(temp);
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
    return page.status === "发现中" && page;
  }, "A running before B starts");
  const runningUrl = await cdp.evaluate("location.href");
  assert.equal(new URL(runningUrl).origin, devUrl, "Debug app uses Vite");
  assert.match(initial.name, /^Windows · [A-Z2-7]{4}$/u);
  assert.equal(initial.count, 0);
  const { device: peerA } = await until(() => packets[0], "A first UDP announcement");
  assert.equal(
    await cdp.evaluate('document.querySelector(".local .device-icon")?.dataset.platform'),
    "windows",
  );
  assert.equal(peerA.displayName, initial.name);
  assert.equal(peerA.platform, "windows");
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
  const restored = await assertDiscoveryReadFailure(cdp, initial);
  const { joined, peerB, timeOrigin } = await assertSubscriptionOrderAndLateSnapshot(
    cdp,
    restored,
    peer,
    instanceId,
    packets,
  );
  assert.notEqual(peerA.deviceId, peerB.deviceId);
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
  await assertTitlebar(cdp);
  await assertLanguagePreference(cdp);
}

async function assertSameIdentityFiltered({ cdp, peer, packets, instanceId, sender, port }) {
  const { device: a } = await until(() => packets[0], "A first UDP announcement");
  peer.send("GO");
  await peer.waitFor("RUNNING");
  const from = (id) => packets.filter(({ device }) => device.instanceId === id);
  await until(
    () => from(a.instanceId).length >= 2 && from(instanceId).length >= 2,
    "both processes announce twice with the same identity",
  );
  const { device: b } = from(instanceId)[0];
  assert.equal(a.deviceId, b.deviceId);
  assert.notEqual(a.instanceId, b.instanceId);
  const page = await readUi(cdp);
  assertHealthyEmpty(page, await readSnapshot(cdp));
  const before = await peerSnapshot(peer);
  assert.equal(before.status.kind, "running");
  assert.deepEqual(before.peers, []);

  const c = testAnnouncement("Windows · AAAA");
  assert.notEqual(c.deviceId, a.deviceId);
  await send(sender, port, { type: "announce", ...c });
  const [joined, found] = await Promise.all([
    rendered(cdp, page.timeOrigin, [rowOf(c)]),
    peerFound(peer),
  ]);
  assert.equal(joined.count, 1);
  for (const snapshot of [found.snapshot, await readSnapshot(cdp), await peerSnapshot(peer)]) {
    assert.deepEqual(snapshot.peers, [rowOf(c)]);
  }
  console.log("same identity filtered, both peers see C", JSON.stringify({ a, b, c }));
}

function logAcceptance(stage, details) {
  console.log(`T07 ${stage}`, JSON.stringify(details));
}

async function discoverLifecyclePeer(
  fixture,
  { label, peer, waiting, timeOrigin, firstA, readyA },
) {
  const { cdp, desktopPid, packets, port } = fixture;
  const instanceId = waiting.payload;
  const bPid = peer.child.pid;
  const aDevice = firstA.device;
  assert.match(instanceId, uuid);
  assert.notEqual(instanceId, aDevice.instanceId);
  assert.notEqual(bPid, desktopPid);
  const aObserved = observePage(
    cdp,
    (page) => page.timeOrigin === timeOrigin && page.status === "发现中" && page.rows.length === 1,
    `${label} rendered on A`,
    5500,
  );
  const goAt = performance.now();
  const start = async () => {
    peer.send("GO");
    return peer.waitForMessage("RUNNING", 5000, goAt);
  };
  const [a, bRunning, bFound, firstB] = await Promise.all([
    aObserved,
    start(),
    peerFound(peer, goAt),
    until(() => announcedAfter(packets, instanceId, goAt), `${label} first UDP announcement`, 5000),
  ]);
  const aSnapshot = await readSnapshot(cdp);
  const bSnapshot = await peerSnapshot(peer);
  const bDevice = firstB.device;
  const readyAt = Math.max(readyA, bRunning.observedAt);
  const aRawMs = a.observedAt - readyAt;
  const bRawMs = bFound.observedAt - readyAt;
  const aMs = Math.max(0, aRawMs);
  const bMs = Math.max(0, bRawMs);
  const udp = await netstat("udp");
  const aEndpoints = udpEndpoints(udp, desktopPid, port);
  const bEndpoints = udpEndpoints(udp, bPid, port);
  logAcceptance("bidirectional", {
    label,
    desktopPid,
    bPid,
    readyA,
    waiting,
    goAt,
    bRunning,
    readyAt,
    a,
    bFound,
    firstB,
    aRawMs,
    bRawMs,
    aMs,
    bMs,
    slowerMs: Math.max(aMs, bMs),
    aEndpoints,
    bEndpoints,
    aSnapshot,
    bSnapshot,
  });
  assert.equal(aEndpoints.length, 1);
  assert.equal(bEndpoints.length, 1);
  assert.deepEqual(aSnapshot.status, { kind: "running" });
  assert.deepEqual(bSnapshot.status, { kind: "running" });
  assert.deepEqual(aSnapshot.peers, [rowOf(bDevice)]);
  assert.deepEqual(bFound.snapshot, bSnapshot);
  assert.deepEqual(bSnapshot.peers, [rowOf(aDevice)]);
  assert.equal(aSnapshot.localName, aDevice.displayName);
  assert.equal(aSnapshot.localPlatform, aDevice.platform);
  assert.equal(bSnapshot.localPlatform, bDevice.platform);
  assert.equal(a.page.name, aDevice.displayName);
  assert.equal(bSnapshot.localName, bDevice.displayName);
  assert.equal(aDevice.platform, "windows");
  assert.equal(bDevice.platform, "windows");
  assert.ok(a.page.nameVisible && a.page.statusVisible && a.page.countVisible);
  assert.equal(a.page.status, "发现中");
  assert.equal(a.page.alertVisible, false);
  assert.deepEqual(a.page.rows, uiRows([bDevice]));
  assert.deepEqual(a.page.pins, uiRows([bDevice]));
  assert.equal(a.page.count, 1);
  assert.ok(Number.isFinite(Number(bRunning.payload)) && Number.isFinite(bFound.unixMs));
  assert.ok(aMs <= 5000 && bMs <= 5000, `${label}: A <- B ${aMs} ms, B <- A ${bMs} ms`);
  return { a, aSnapshot, bSnapshot, bDevice };
}

async function assertLifecycleChange(cdp, before, page, peers, label) {
  const snapshot = await readSnapshot(cdp);
  const probe = await readProbe(cdp);
  const [listenerId] = before.probe.activeIds;
  const dispatched = probe.windowDispatches.slice(before.probe.windowDispatches.length);
  const callbacks = probe.appCallbacks.slice(before.probe.appCallbacks.length);
  logAcceptance("visible change", { label, page, snapshot, dispatched, callbacks });
  assert.equal(page.timeOrigin, before.probe.timeOrigin);
  assert.equal(probe.timeOrigin, page.timeOrigin);
  assert.deepEqual(probe.activeIds, [listenerId]);
  assert.deepEqual(probe.dispatchIds, []);
  assert.deepEqual(snapshot, { ...before.snapshot, sequence: before.snapshot.sequence + 1, peers });
  assert.deepEqual(dispatched, [snapshot]);
  assert.equal(callbacks.length, 1);
  assert.equal(callbacks[0].id, listenerId);
  assert.deepEqual(callbacks[0].payload, snapshot);
  assert.equal(page.name, snapshot.localName);
  if (!peers.length) assertHealthyEmpty(page, snapshot);
  return { snapshot, probe };
}

function watchEmptyDeviceDom() {
  const peers = () =>
    document.querySelector('ul[aria-label="在线设备"] > li > button.device-row, .peers button');
  if (!peers()) throw new Error("expected a visible peer before watching its removal");
  window.__t13EmptyDeviceDomAt = null;
  const observer = new MutationObserver(() => {
    if (peers()) return;
    window.__t13EmptyDeviceDomAt = performance.now();
    observer.disconnect();
  });
  observer.observe(document.body, { childList: true, subtree: true });
  return performance.now();
}

async function assertDesktopPair(fixture, variant, aDevice, timeOrigin) {
  const { cdp: aCdp, desktopPid: aPid, packets, port } = fixture;
  const temp = await realpath(tmpdir());
  const prefix = "local-first-t13-";
  const profile = await mkdtemp(join(temp, prefix));
  const source = variant === "release" ? releaseOrigin : devUrl;
  const cVariant = variant === "dev" ? "debug-exe" : variant;
  const runs = [];
  try {
    for (const label of ["C0", "C1"]) {
      const debugPort = await freeDebugPort();
      const instances = new Set(packets.map(({ device }) => device.instanceId));
      const app = launchDesktop(profile, debugPort, { [discoveryPort]: String(port) }, cVariant);
      const pid = app.child.pid;
      const deadline = app.launchedAt + 30_000;
      let cdp;
      let proof;
      let cleanup;
      console.log(
        "T13 desktop C launch",
        JSON.stringify({
          label,
          pid,
          debugPort,
          port,
          path: app.desktopPath,
          launchedAt: app.launchedAt,
        }),
      );
      try {
        cdp = await attach(app, debugPort, {
          timeout: Math.max(0, deadline - performance.now()),
          origin: source,
          inspect: async () => {
            if (!app.owned.size) await ownedProcesses(app);
          },
        });
        const [first, running] = await Promise.all([
          until(
            () =>
              packets.find(
                ({ device, receivedAt }) =>
                  receivedAt >= app.launchedAt && !instances.has(device.instanceId),
              ),
            `${label} first announcement`,
            Math.max(0, deadline - performance.now()),
          ),
          observePage(
            cdp,
            (page) => page.status === "发现中" && new URL(page.url).origin === source,
            `${label} running document`,
            Math.max(0, deadline - performance.now()),
          ),
        ]);
        const ready = Math.max(first.receivedAt, running.observedAt);
        assert.ok(ready <= deadline, `${label} exceeded the startup deadline`);
        const cDevice = first.device;
        assert.notEqual(cDevice.deviceId, aDevice.deviceId);
        const cPort = await transferPortOf(pid);
        fixture.cPorts.set(cDevice.instanceId, cPort);
        assert.equal(JSON.parse(first.wire).transferPort, cPort);
        const remaining = Math.max(0, ready + 5000 - performance.now());
        const [onA, onC] = await Promise.all([
          observeRendered(aCdp, timeOrigin, [cDevice], "发现中", remaining),
          observeRendered(cdp, running.page.timeOrigin, [aDevice], "发现中", remaining),
        ]);
        const aMs = onA.observedAt - ready;
        const cMs = onC.observedAt - ready;
        assert.ok(aMs <= 5000 && cMs <= 5000, `${label}: A <- C ${aMs} ms, C <- A ${cMs} ms`);
        const [aSnapshot, cSnapshot] = await Promise.all([readSnapshot(aCdp), readSnapshot(cdp)]);
        assert.deepEqual(aSnapshot.peers, [rowOf(cDevice)]);
        assert.deepEqual(cSnapshot.peers, [rowOf(aDevice)]);
        for (const [device, page, snapshot] of [
          [aDevice, onA.page, aSnapshot],
          [cDevice, onC.page, cSnapshot],
        ]) {
          const name = `Windows · ${device.deviceId.slice(0, 4)}`;
          assert.equal(device.displayName, name);
          assert.equal(page.name, name);
          assert.equal(snapshot.localName, name);
          assert.equal(device.platform, "windows");
          assert.equal(snapshot.localPlatform, device.platform);
          assert.deepEqual(snapshot.status, { kind: "running" });
        }
        const owned = await ownedProcesses(app);
        app.desktop = owned.find((entry) => isDesktopProcess(app, entry));
        assert.equal(app.desktop?.pid, pid, `${label} direct desktop executable`);
        const cdpListener = await assertDesktopAndLoopback(pid, debugPort);
        await assertCdpListener(app, cdpListener);
        await assertSingleEndpoint(pid, port, label);
        const aTransferPort = await transferPortOf(aPid);
        const cTransferPort = fixture.cPorts.get(cDevice.instanceId);
        assert.equal(aTransferPort, fixture.aPort);
        proof = {
          label,
          desktop: app.desktop,
          source,
          debugPort,
          cdpListener,
          first,
          running,
          startupMs: ready - app.launchedAt,
          aMs,
          cMs,
          onA,
          onC,
          aSnapshot,
          cSnapshot,
          nativeListeners: [`${loopback}:${aTransferPort}`, `${loopback}:${cTransferPort}`],
        };
      } catch (error) {
        console.error(`T13 desktop ${label} pid=${pid}`, error);
        throw error;
      } finally {
        cdp?.close();
        await stopAcceptanceDesktop(app, label);
        const [cdpListeners, udp, empty] = await Promise.all([
          tcpListeners(debugPort),
          netstat("udp"),
          observeRendered(aCdp, timeOrigin, [], "发现中", 5000),
        ]);
        const udpLeft = udpEndpoints(udp, pid, port);
        assert.deepEqual(cdpListeners, []);
        assert.deepEqual(udpLeft, []);
        assertHealthyEmpty(empty.page, await readSnapshot(aCdp));
        cleanup = { exit: app.exit, cdpListeners, udpLeft, aEmptyAt: empty.observedAt };
        assert.equal(cleanup.exit?.code, 0, `${label} should shut down normally`);
      }
      runs.push({ ...proof, cleanup });
    }
    const [c0, c1] = runs.map(({ first }) => first.device);
    assert.deepEqual(rowOf(c1), rowOf(c0));
    assert.notEqual(c1.instanceId, c0.instanceId);
    await access(join(profile, "identity-a", "ed25519.pk8"));
  } finally {
    await removeProfile(profile, temp, prefix);
  }
  await assert.rejects(access(profile), { code: "ENOENT" });
  console.log(
    "T13 desktop pair",
    JSON.stringify({ variant, aPid, aDevice, port, runs, profileRemoved: true }),
  );
}

async function assertOfflineLifecycle(fixture, variant) {
  const {
    app,
    peer,
    waiting,
    cdp,
    port,
    debugPort,
    packets,
    goodbyes,
    desktopPid,
    desktopDeadline,
    startPeer,
  } = fixture;
  const expectedOrigin = variant === "release" ? releaseOrigin : devUrl;
  const initial = await observePage(
    cdp,
    (page) => page.status === "发现中" && new URL(page.url).origin === expectedOrigin,
    `healthy A document at ${expectedOrigin} (attached at ${cdp.attachedUrl})`,
    Math.max(0, desktopDeadline - performance.now()),
  );
  assert.ok(initial.observedAt <= desktopDeadline, "A exceeded the startup deadline");
  const [initialSnapshot, firstA, vite, owned] = await Promise.all([
    readSnapshot(cdp),
    until(() => packets[0], "initial A announcement", 5000),
    tcpListeners(devPort),
    ownedProcesses(app),
  ]);
  const aDevice = firstA.device;
  const readyA = Math.max(initial.observedAt, firstA.receivedAt);
  assert.ok(readyA <= desktopDeadline, "A first announcement exceeded the startup deadline");
  const workspaceManifest = await readFile("Cargo.toml", "utf8");
  const expectedCoreVersion = /^version = "([^"]+)"$/mu.exec(workspaceManifest)?.[1];
  assert.ok(expectedCoreVersion, "workspace Core version");
  const coreVersion = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('core_version')");
  assert.equal(coreVersion, expectedCoreVersion);
  const viteOwners = owned.filter(({ pid }) => vite.some((listener) => listener.pid === pid));
  logAcceptance("native A ready", {
    variant,
    command: variant === "dev" ? 'cmd.exe /d /s /c "pnpm tauri dev"' : app.desktopPath,
    desktop: app.desktop,
    attachedUrl: cdp.attachedUrl,
    initial,
    initialSnapshot,
    firstA,
    readyA,
    startupMs: readyA - app.launchedAt,
    coreVersion,
    udpPort: port,
    group,
    debugPort,
    vite,
    viteOwners,
  });
  assertHealthyEmpty(initial.page, initialSnapshot);
  await assertTitlebar(cdp);
  assert.ok(initial.page.nameVisible && initial.page.statusVisible && initial.page.countVisible);
  assert.match(aDevice.displayName, /^Windows · [A-Z2-7]{4}$/u);
  assert.equal(aDevice.displayName, initialSnapshot.localName);
  assert.equal(aDevice.displayName, initial.page.name);
  assert.equal(aDevice.platform, "windows");
  if (variant === "release") {
    assert.deepEqual(vite, [], "Release must run with Vite off");
  } else {
    assert.deepEqual(
      vite.map(({ address }) => address),
      [`${loopback}:${devPort}`],
    );
    if (variant === "dev") assert.equal(viteOwners.length, 1, "Vite belongs to this dev launch");
  }
  const cdpListener = await assertDesktopAndLoopback(desktopPid, debugPort);
  await assertCdpListener(app, cdpListener);
  assert.equal(await transferPortOf(desktopPid), fixture.aPort);
  await assertSingleEndpoint(desktopPid, port);

  const b0 = await discoverLifecyclePeer(fixture, {
    label: "B0",
    peer,
    waiting,
    timeOrigin: initial.page.timeOrigin,
    firstA,
    readyA,
  });
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  const timeOrigin = await reload(cdp, b0.a.page.timeOrigin);
  const afterReload = await rendered(cdp, timeOrigin, [b0.bDevice]);
  const probe = await readProbe(cdp);
  const reads = requestsFor(probe, "snapshot");
  assert.equal(reads.length, 1);
  assert.deepEqual(reads[0].result, b0.aSnapshot);
  assert.equal(probe.timeOrigin, timeOrigin);
  assert.deepEqual(probe.windowDispatches, []);
  assert.deepEqual(probe.appCallbacks, []);
  const listener = assertWindowListener(probe, variant !== "release");
  assert.ok(listener.at <= reads[0].requestedAt);
  assert.deepEqual(afterReload, { ...b0.a.page, timeOrigin });
  assert.deepEqual(await peerSnapshot(peer), b0.bSnapshot);
  assert.ok((await ownedProcesses(app)).some((entry) => sameProcess(app.desktop, entry)));
  await assertSingleEndpoint(desktopPid, port);
  logAcceptance("reload", {
    desktopPid,
    before: b0.a.page,
    after: afterReload,
    probe,
    bSnapshot: b0.bSnapshot,
  });

  const peerGoodbyes = (id) => goodbyes.filter(({ instanceId }) => instanceId === id);
  const normalPage = observeRendered(cdp, timeOrigin, [], "发现中", 5000);
  const stopAt = performance.now();
  const stop = async () => {
    peer.send("STOP");
    return until(() => peer.exit, "B0 normal exit", 5000);
  };
  const [normal, normalExit, goodbye] = await Promise.all([
    normalPage,
    stop(),
    until(() => peerGoodbyes(b0.bDevice.instanceId)[0], "B0 UDP goodbye", 5000),
  ]);
  assert.equal(goodbye.deviceId, b0.bDevice.deviceId);
  const normalRawMs = normal.observedAt - goodbye.receivedAt;
  const normalMs = Math.max(0, normalRawMs);
  logAcceptance("normal offline", { stopAt, normalExit, goodbye, normal, normalRawMs, normalMs });
  assert.equal(normalExit.code, 0);
  assert.equal(normalExit.signal, null);
  assert.ok(normalMs <= 1000, `B0 goodbye to empty DOM: ${normalMs} ms`);
  const normalChange = await assertLifecycleChange(
    cdp,
    { snapshot: b0.aSnapshot, probe },
    normal.page,
    [],
    "B0 offline",
  );
  await sleep(Math.max(0, goodbye.receivedAt + 4000 - performance.now()));
  const b0Goodbyes = peerGoodbyes(b0.bDevice.instanceId);
  const b0Later = announcedAfter(packets, b0.bDevice.instanceId, goodbye.receivedAt);
  assert.deepEqual(b0Goodbyes, [goodbye]);
  assert.equal(b0Later, undefined);
  assertHealthyEmpty(await readUi(cdp), await readSnapshot(cdp));
  const quiet = await readProbe(cdp);
  assert.deepEqual(quiet.appCallbacks, normalChange.probe.appCallbacks);
  assert.deepEqual(quiet.windowDispatches, normalChange.probe.windowDispatches);
  logAcceptance("after goodbye", {
    observedMs: performance.now() - goodbye.receivedAt,
    goodbyeCount: b0Goodbyes.length,
    laterAnnouncements: 0,
  });

  const peer1 = startPeer();
  const b1 = await discoverLifecyclePeer(fixture, {
    label: "B1",
    peer: peer1,
    waiting: await peer1.waitForMessage("WAITING"),
    timeOrigin,
    firstA,
    readyA,
  });
  const b1Change = await assertLifecycleChange(
    cdp,
    normalChange,
    b1.a.page,
    [rowOf(b1.bDevice)],
    "B1 online",
  );
  const afterJoin = performance.now();
  const heartbeat = await until(
    () => announcedAfter(packets, b1.bDevice.instanceId, afterJoin),
    "B1 new UDP heartbeat",
    5000,
  );
  const clockRequestedAt = performance.now();
  const pageClock = await cdp.evaluate(`(${watchEmptyDeviceDom.toString()})()`);
  const clockObservedAt = performance.now();
  await until(() => performance.now() >= heartbeat.receivedAt + 1500, "B1 termination phase", 2500);
  const crashPage = observeRendered(cdp, timeOrigin, [], "发现中", 15_000);
  const killAt = performance.now();
  const terminate = async () => {
    assert.equal(peer1.child.kill(), true);
    return until(() => peer1.exit, "B1 forced exit", 5000);
  };
  const [crash, crashExit] = await Promise.all([crashPage, terminate()]);
  const lastB1 = packets.findLast(({ device }) => device.instanceId === b1.bDevice.instanceId);
  const killAfterMs = killAt - lastB1.receivedAt;
  const crashMs = crash.observedAt - lastB1.receivedAt;
  const emptyPageClock = await cdp.evaluate("window.__t13EmptyDeviceDomAt");
  assert.ok(Number.isFinite(emptyPageClock) && emptyPageClock >= pageClock);
  // The WebView clock sample occurred between sending the CDP request and receiving its reply.
  const pageElapsedMs = emptyPageClock - pageClock;
  const emptyDomMinMs = clockRequestedAt + pageElapsedMs - lastB1.receivedAt;
  const emptyDomMaxMs = clockObservedAt + pageElapsedMs - lastB1.receivedAt;
  const b1Goodbyes = peerGoodbyes(b1.bDevice.instanceId);
  logAcceptance("forced offline", {
    heartbeat,
    lastB1,
    killAt,
    killAfterMs,
    crashExit,
    goodbyeCount: b1Goodbyes.length,
    crash,
    crashMs,
    clockRequestedAt,
    pageClock,
    clockObservedAt,
    emptyPageClock,
    emptyDomMinMs,
    emptyDomMaxMs,
  });
  assert.equal(crashExit.code, null);
  assert.equal(crashExit.signal, "SIGTERM");
  assert.ok(
    killAfterMs >= 1000 && killAfterMs <= 2500,
    `B1 terminated ${killAfterMs} ms after last announcement`,
  );
  assert.deepEqual(b1Goodbyes, []);
  assert.ok(
    emptyDomMinMs >= 12_000 && emptyDomMaxMs <= 13_000,
    `B1 last announcement to empty DOM: ${emptyDomMinMs}–${emptyDomMaxMs} ms (polled at ${crashMs} ms)`,
  );
  const crashChange = await assertLifecycleChange(cdp, b1Change, crash.page, [], "B1 offline");

  const peer2 = startPeer();
  const b2 = await discoverLifecyclePeer(fixture, {
    label: "B2",
    peer: peer2,
    waiting: await peer2.waitForMessage("WAITING"),
    timeOrigin,
    firstA,
    readyA,
  });
  await assertLifecycleChange(cdp, crashChange, b2.a.page, [rowOf(b2.bDevice)], "B2 online");
  assert.deepEqual(peerGoodbyes(b1.bDevice.instanceId), []);
  assert.ok((await ownedProcesses(app)).some((entry) => sameProcess(app.desktop, entry)));
  const ids = [
    aDevice.instanceId,
    b0.bDevice.instanceId,
    b1.bDevice.instanceId,
    b2.bDevice.instanceId,
  ];
  assert.notEqual(aDevice.deviceId, b0.bDevice.deviceId);
  assert.equal(b1.bDevice.deviceId, b0.bDevice.deviceId);
  assert.equal(b2.bDevice.deviceId, b0.bDevice.deviceId);
  assert.equal(b1.bDevice.displayName, b0.bDevice.displayName);
  assert.equal(b2.bDevice.displayName, b0.bDevice.displayName);
  assert.equal(new Set(ids).size, 4);
  logAcceptance("lifecycle", {
    variant,
    desktopPid,
    bPids: [peer.child.pid, peer1.child.pid, peer2.child.pid],
    ids,
    timeOrigin,
  });
  await stopProcess(peer2, "B2", () => peer2.send("STOP"));
  const b2Empty = await observeRendered(cdp, timeOrigin, [], "发现中", 5000);
  assertHealthyEmpty(b2Empty.page, await readSnapshot(cdp));
  await assertDesktopPair(fixture, variant, aDevice, timeOrigin);
}

async function clickButton(cdp, text) {
  const clicked = await cdp.evaluate(`(() => {
    const button = [...document.querySelectorAll("button")].find((entry) => entry.textContent.trim() === ${JSON.stringify(text)});
    button?.click();
    return Boolean(button);
  })()`);
  assert.equal(clicked, true, `missing button ${text}`);
}

async function readReceiveDialog(cdp) {
  return cdp.evaluate(`(() => {
    const dialog = document.querySelector("dialog[open]");
    if (!dialog) return { dialogCount: document.querySelectorAll("dialog[open]").length };
    return {
      dialogCount: document.querySelectorAll("dialog[open]").length,
      title: dialog.querySelector("#dialog-title")?.textContent.trim(),
      total: dialog.querySelector("#receive-total")?.textContent.trim(),
      names: [...dialog.querySelectorAll(".receive-file .name")].map((entry) => entry.textContent),
      sizes: [...dialog.querySelectorAll(".receive-file .size")].map((entry) => entry.textContent),
      locationText: dialog.querySelector(".receive-location")?.textContent.trim(),
      queueHint: dialog.querySelector(".receive-queue")?.textContent.trim(),
      countdown: dialog.querySelector(".receive-countdown")?.textContent.trim(),
      checked: [...dialog.querySelectorAll(".receive-file input")].map((entry) => entry.checked),
      acceptText: dialog.querySelector(".send-button")?.textContent.trim(),
    };
  })()`);
}

async function assertReceiveLayout(cdp, offer) {
  const files = Array.from({ length: 12 }, (_, index) => ({
    index,
    name: `产品体验调研_2026年12月_华东区域_第${index + 1}版.pdf`,
    size: "1048576",
  }));
  const pending = {
    ...offer,
    transferId: crypto.randomUUID(),
    firstFileName: files[0].name,
    fileCount: files.length,
    totalBytes: String(files.length * 1048576),
    pending: { files, expiresAt: Date.now() + 60_000 },
  };
  const records = [pending, { ...pending, transferId: crypto.randomUUID() }];
  const sequence = (await readTransferSnapshot(cdp)).sequence + 1;
  await cdp.evaluate(
    `window.dispatchEvent(new CustomEvent("transfers-changed", {detail: ${JSON.stringify({ sequence, records })}}))`,
  );
  await until(
    () => cdp.evaluate('!!document.querySelector("dialog[open] .receive-file input")'),
    "queued receive file list",
  );
  await cdp.evaluate('document.querySelector(".receive-file input").click()');
  await twoFrames(cdp);
  const dialog = await readReceiveDialog(cdp);
  assert.equal(dialog.total, "12 个文件 · 12.0 MiB");
  assert.equal(dialog.acceptText, "接收 11 个");
  assert.equal(dialog.queueHint, "另有 1 笔排队");
  assert.equal(
    await cdp.evaluate('document.querySelector(".receive-all .size").textContent'),
    "已选 11/12 · 11.0 MiB",
  );

  try {
    for (const [width, height] of [
      [320, 400],
      [800, 540],
    ]) {
      await cdp.command("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: false,
      });
      for (const theme of ["light", "dark"]) {
        await cdp.evaluate(`document.querySelector(".app").dataset.theme = "${theme}"`);
        await twoFrames(cdp);
        const layout = await cdp.evaluate(`(() => {
          const dialog = document.querySelector("dialog[open]");
          const list = dialog.querySelector(".file-list");
          const all = dialog.querySelector(".receive-all");
          const name = list.querySelector(".name");
          const stem = name.querySelector(".file-stem");
          const tail = name.querySelector(".file-tail");
          const meta = dialog.querySelector(".receive-meta");
          const box = dialog.getBoundingClientRect();
          const visible = el => {
            const r = el.getBoundingClientRect();
            return r.top >= box.top && r.bottom <= box.bottom && r.left >= box.left &&
              r.right <= box.right && el.contains(document.elementFromPoint(r.x+r.width/2, r.y+r.height/2));
          };
          list.scrollTop = 0;
          const firstTop = all.getBoundingClientRect().top;
          const fullName = name.title === name.textContent && stem.scrollWidth > stem.clientWidth &&
            tail.textContent.endsWith("1版.pdf") && visible(tail);
          list.scrollTop = list.scrollHeight;
          return {
            fits: box.top >= 0 && box.bottom <= innerHeight && box.left >= 0 && box.right <= innerWidth,
            noOverflow: dialog.scrollHeight === dialog.clientHeight && dialog.scrollWidth === dialog.clientWidth &&
              list.scrollWidth === list.clientWidth,
            header: visible(meta) && meta.offsetHeight <= 20,
            fullName,
            fixedSelection: list.scrollTop > 0 && all.getBoundingClientRect().top === firstTop && visible(all),
            actions: [...dialog.querySelectorAll("button")].every(b => visible(b) && b.scrollHeight <= b.clientHeight),
          };
        })()`);
        assert.ok(
          Object.values(layout).every(Boolean),
          `${width} ${theme}: ${JSON.stringify(layout)}`,
        );
      }
    }
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
  }
}

async function assertReceive(fixture) {
  const { peer, cdp, packets, downloads, instanceId } = fixture;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  peer.send("GO");
  await peerFound(peer);
  const bPacket = await until(
    () => packets.find((packet) => JSON.parse(packet.wire).instanceId === instanceId),
    "B announcement",
  );
  const b = JSON.parse(bPacket.wire);
  await until(async () => {
    const snapshot = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('discovery_snapshot')");
    return snapshot.peers?.some((entry) => entry.deviceId === b.deviceId) ? snapshot : undefined;
  }, "A sees B");
  peer.send("OFFER_FILES");
  const dialog = await until(async () => {
    const current = await readReceiveDialog(cdp);
    return current.dialogCount === 1 ? current : undefined;
  }, "receive dialog");
  const waitingStatus = await until(async () => {
    const text = await cdp.evaluate(`document.querySelector(".row-status")?.textContent.trim()`);
    return text === "请求发送" ? text : undefined;
  }, "waiting receive status");
  const first = (await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')"))
    .records[0];
  const title = dialog.title;
  const names = dialog.names;
  const sizes = dialog.sizes;
  const locationText = dialog.locationText;
  assert.equal(title, `来自 Windows · ${b.deviceId.slice(0, 4)}`);
  assert.equal(dialog.total, "3 个文件 · 64.0 KiB");
  assert.deepEqual(names, ["样本.bin", "CON.txt", "图<片>?*.txt. "]);
  assert.deepEqual(sizes, ["64.0 KiB", "0 B", "3 B"]);
  assert.equal(locationText, "保存到「下载」");
  assert.equal(waitingStatus, "请求发送");
  await clickButton(cdp, "接收");
  const doneStatus = await until(async () => {
    const text = await cdp.evaluate(`document.querySelector(".row-status")?.textContent.trim()`);
    return text === "已接收" ? text : undefined;
  }, "received status");
  assert.deepEqual(JSON.parse(await peer.waitFor("FILE_RESULTS", 22_000)), {
    [first.transferId]: "completed",
  });
  assert.equal(doneStatus, "已接收");
  const received = (
    await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')")
  ).records.find((record) => record.transferId === first.transferId);
  assert.deepEqual([received.acceptedCount, received.totalBytes], [3, "65542"]);
  const expected = new Map([
    ["样本.bin", Buffer.from("old0")],
    ["样本 (1).bin", Buffer.from("old1")],
    ["样本 (2).bin", Buffer.from(Array.from({ length: 65539 }, (_, i) => i % 251))],
    ["_CON.txt", Buffer.alloc(0)],
    ["图_片___.txt", Buffer.from([0, 255, 1])],
  ]);
  assert.deepEqual((await readdir(downloads)).sort(), [...expected.keys()].sort());
  for (const [name, bytes] of expected)
    assert.deepEqual(await readFile(join(downloads, name)), bytes);

  peer.send("OFFER_PAIR");
  const queued = await until(async () => {
    const snapshot = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
    const pending = snapshot.records.filter((record) => record.pending);
    return pending.length === 2 ? pending : undefined;
  }, "two pending receives");
  const [head, next] = queued;
  await until(async () => {
    const current = await readReceiveDialog(cdp);
    return current.dialogCount === 1 ? current : undefined;
  }, "queued receive dialog");
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  const restored = await until(async () => {
    const current = await readReceiveDialog(cdp);
    return current.dialogCount === 1 ? current : undefined;
  }, "restored receive dialog");
  const restoredSnap = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
  const restoredHead = restoredSnap.records.find((record) => record.transferId === head.transferId);
  const restoredNext = restoredSnap.records.find((record) => record.transferId === next.transferId);
  const dialogCount = restored.dialogCount;
  const queueHint = restored.queueHint;
  const restoredName = restoredHead.firstFileName;
  assert.deepEqual(
    [dialogCount, queueHint, restoredName],
    [1, "另有 1 笔排队", head.firstFileName],
  );
  await until(() => Date.now() - next.startedAt >= 6000, "second request aged", 10_000);
  const beforeTick = await readReceiveDialog(cdp);
  await cdp.evaluate(`document.querySelectorAll("dialog[open] .receive-file input")[1]?.click()`);
  await until(async () => {
    const current = await readReceiveDialog(cdp);
    return current.checked?.[1] === false ? current : undefined;
  }, "unchecked second receive file");
  const afterTick = await until(async () => {
    const current = await readReceiveDialog(cdp);
    return current.countdown && current.countdown !== beforeTick.countdown ? current : undefined;
  }, "countdown tick after uncheck");
  assert.deepEqual([afterTick.checked, afterTick.acceptText], [[true, false], "接收 1 个"]);
  await cdp.evaluate(`document.querySelectorAll("dialog[open] .receive-file input")[0]?.click()`);
  await until(async () => {
    const current = await readReceiveDialog(cdp);
    return current.checked?.every((checked) => !checked) ? current : undefined;
  }, "cleared receive selection");
  await clickButton(cdp, "拒绝");
  const nextDialog = await until(async () => {
    const current = await readReceiveDialog(cdp);
    return current.dialogCount === 1 && !current.queueHint && current.countdown
      ? current
      : undefined;
  }, "next receive dialog");
  const afterReject = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
  const nextRecord = afterReject.records.find((record) => record.transferId === next.transferId);
  const nextName = nextRecord.firstFileName;
  const restoredDeadline = nextRecord.pending.expiresAt;
  assert.equal(nextName, next.firstFileName);
  assert.equal(restoredDeadline, next.pending.expiresAt);
  assert.deepEqual([nextDialog.checked, nextDialog.acceptText], [[true, true], "接收"]);
  const remaining = await until(async () => {
    const current = await readReceiveDialog(cdp);
    const value = Number((current.countdown ?? "").match(/(\d+)/)?.[1]);
    return value <= 54 && value > 0 ? value : undefined;
  }, "countdown within 54 seconds");
  assert.ok(remaining <= 54 && remaining > 0);
  const timed = await until(
    async () => {
      const snapshot = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
      const record = snapshot.records.find((entry) => entry.transferId === next.transferId);
      const toast = await cdp.evaluate(
        `document.querySelector(".receive-toast")?.textContent.trim()`,
      );
      const status = await cdp.evaluate(
        `document.querySelector(".row-status")?.textContent.trim()`,
      );
      const dialogAfter = await cdp.evaluate(`document.querySelectorAll("dialog[open]").length`);
      return record?.state?.kind === "rejected" && record.state.reason === "timeout"
        ? { dialogAfter, toast, finalStatus: status, elapsedMs: Date.now() - next.startedAt }
        : undefined;
    },
    "timeout",
    75_000,
  );
  const dialogAfter = timed.dialogAfter;
  const toast = timed.toast;
  const finalStatus = timed.finalStatus;
  const elapsedMs = timed.elapsedMs;
  assert.deepEqual([dialogAfter, toast, finalStatus], [0, "已超时，自动拒绝", "已超时"]);
  await until(
    () => cdp.evaluate('!document.querySelector(".receive-toast")'),
    "timeout toast disappears without reloading",
    5000,
  );
  assert.ok(elapsedMs >= 59_000 && elapsedMs < 65_000);
  assert.deepEqual(JSON.parse(await peer.waitFor("FILE_RESULTS", 90_000)), {
    [head.transferId]: "declined",
    [next.transferId]: "timeout",
  });
  timeOrigin = await reload(cdp, timeOrigin);
  await until(
    async () => (await readProbe(cdp))?.transfer.reads.length > 0,
    "transfer snapshot after reloading the expired request",
  );
  await twoFrames(cdp);
  const toastAfterReload = await cdp.evaluate(
    `document.querySelector(".receive-toast")?.textContent.trim()`,
  );
  assert.equal(toastAfterReload, undefined);
  assert.deepEqual((await readdir(downloads)).sort(), [...expected.keys()].sort());
  await assertReceiveLayout(cdp, first);
  void restoredNext;
}

async function respond(cdp, transferId, indices) {
  return cdp.evaluate(
    `window.__TAURI_INTERNALS__.invoke("transfer_respond", ${JSON.stringify({ transferId, indices })})`,
  );
}

async function assertTransferStartup(fixture) {
  const { app, peer, cdp, packets, goodbyes } = fixture;
  const first = await until(() => packets[0], "A first UDP announcement");
  const a = JSON.parse(first.wire);
  peer.send("GO");
  await peerFound(peer);
  peer.send("OFFER");
  assert.notEqual(a.transferPort, 45679);
  const pending = await until(async () => {
    const snapshot = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
    return snapshot.records.length === 1 ? snapshot : undefined;
  }, "pending receive record");
  const r = pending.records[0];
  assert.equal(r.direction, "receive");
  assert.equal(r.state.kind, "waiting");
  assert.deepEqual(r.pending.files, [{ index: 0, name: "样本.bin", size: "65539" }]);
  assert.equal(r.pending.expiresAt - r.startedAt, 60_000);
  await until(() => cdp.evaluate('!!document.querySelector("dialog[open]")'), "single file dialog");
  const single = await readReceiveDialog(cdp);
  assert.deepEqual(single.names, ["样本.bin"]);
  assert.deepEqual(single.sizes, ["64.0 KiB"]);
  assert.equal(single.total, undefined);
  assert.equal(single.acceptText, "接收");
  assert.equal(await cdp.evaluate('document.querySelectorAll("dialog[open] input").length'), 0);
  await assert.rejects(respond(cdp, crypto.randomUUID(), []));
  await assert.rejects(respond(cdp, r.transferId, [1]));
  await assert.rejects(respond(cdp, r.transferId, [0, 0]));
  await respond(cdp, r.transferId, []);
  await assert.rejects(respond(cdp, r.transferId, []));
  assert.deepEqual(JSON.parse(await peer.waitFor("DECLINED", 22_000)), {
    deviceId: a.deviceId,
    address: `127.0.0.1:${a.transferPort}`,
    reason: "declined",
  });
  const ended = await until(async () => {
    const snapshot = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
    return snapshot.records[0]?.state?.kind === "rejected" ? snapshot : undefined;
  }, "declined receive record");
  assert.deepEqual(ended.records[0].state, { kind: "rejected", reason: "declined" });
  assert.equal("pending" in ended.records[0], false);
  await assertRetryDenied(cdp, ended.records[0].transferId);
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  for (let round = 0; round < 2; round += 1) {
    timeOrigin = await reload(cdp, timeOrigin);
    const probe = await until(
      async () => {
        const current = await readProbe(cdp);
        return current?.transfer?.reads?.length ? current : undefined;
      },
      "transfer snapshot read",
      5000,
    );
    assert.deepEqual(probe.transfer, {
      active: [1, 1],
      reads: [ended],
      nativeListens: 0,
    });
  }
  cdp.close();
  await stopDesktop(app);
  await until(() => goodbyes.some((g) => g.instanceId === a.instanceId), "A goodbye", 2000);
  assert.deepEqual(await tcpListeners(a.transferPort), []);
  const rebound = createServer();
  rebound.listen(a.transferPort, loopback);
  await once(rebound, "listening", { signal: AbortSignal.timeout(3000) });
  rebound.close();
  await once(rebound, "close", { signal: AbortSignal.timeout(3000) });
}

async function pressKey(cdp, key, windowsVirtualKeyCode) {
  const extra =
    key === "Enter"
      ? { code: "Enter", text: "\r", unmodifiedText: "\r" }
      : key === "Tab"
        ? { code: "Tab" }
        : { code: key };
  await cdp.command("Input.dispatchKeyEvent", {
    type: "keyDown",
    key,
    windowsVirtualKeyCode,
    nativeVirtualKeyCode: windowsVirtualKeyCode,
    ...extra,
  });
  await cdp.command("Input.dispatchKeyEvent", {
    type: "keyUp",
    key,
    windowsVirtualKeyCode,
    nativeVirtualKeyCode: windowsVirtualKeyCode,
    ...extra,
  });
}

async function assertSendErrorLayout(cdp) {
  const measure = () =>
    cdp.evaluate(`(() => {
      const status = document.querySelector(".radar-header [role=status]");
      const button = document.querySelector(".radar-header .send-wrap");
      const error = document.querySelector(".send-error");
      const header = document.querySelector(".radar-header");
      const statusBox = status.getBoundingClientRect();
      const buttonBox = button.getBoundingClientRect();
      const errorBox = error.getBoundingClientRect();
      const headerBox = header.getBoundingClientRect();
      const overlap = !(
        errorBox.bottom <= buttonBox.top ||
        errorBox.top >= buttonBox.bottom ||
        errorBox.right <= buttonBox.left ||
        errorBox.left >= buttonBox.right
      );
      const original = error.textContent;
      error.textContent = "无法读取「这是一段用来检查折行的超长文件名称ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789」";
      const longWraps = error.scrollWidth <= error.clientWidth + 1 && error.getBoundingClientRect().height > 16;
      error.textContent = original;
      return {
        singleRow: statusBox.right + 8 <= buttonBox.left &&
          statusBox.top >= buttonBox.top && statusBox.bottom <= buttonBox.bottom,
        errorOwnRow: errorBox.top >= Math.max(statusBox.bottom, buttonBox.bottom) + 7,
        strip: [...button.querySelectorAll("button")].map(el => {
          const r = el.getBoundingClientRect();
          return [r.width, r.height, r.left - buttonBox.left, r.top - buttonBox.top];
        }),
        errorWide: errorBox.width >= headerBox.width * 0.7,
        overlapsButton: overlap,
        overflow:
          document.documentElement.scrollWidth > document.documentElement.clientWidth + 1 ||
          document.body.scrollWidth > document.body.clientWidth + 1,
        longWraps,
      };
    })()`);

  const viewports = [
    [800, 540],
    [320, 400],
  ];
  try {
    for (const [width, height] of viewports) {
      await cdp.command("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await twoFrames(cdp);
      for (const theme of ["light", "dark"]) {
        await setTheme(cdp, theme);
        const layout = await measure();
        assert.deepEqual(layout.strip, [
          [32, 32, 0, 0],
          [32, 32, width === 320 ? 38 : 40, 0],
          [32, 32, width === 320 ? 76 : 80, 0],
        ]);
        assert.equal(
          layout.singleRow,
          true,
          `${width}x${height} ${theme} discovery status and send stay on one row`,
        );
        assert.equal(
          layout.errorOwnRow,
          true,
          `${width}x${height} ${theme} error occupies its own row`,
        );
        assert.equal(layout.errorWide, true, `${width}x${height} ${theme} error spans the header`);
        assert.equal(
          layout.overlapsButton,
          false,
          `${width}x${height} ${theme} error does not cover send`,
        );
        assert.equal(layout.overflow, false, `${width}x${height} ${theme} no horizontal overflow`);
        assert.equal(layout.longWraps, true, `${width}x${height} ${theme} long error wraps`);
      }
    }
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
    await setTheme(cdp, "light");
  }
}

async function readSendButton(cdp) {
  return cdp.evaluate(`(() => {
    const button = document.querySelector(".radar-header .send-button");
    const wrap = button?.parentElement;
    return {
      label: button?.getAttribute("aria-label"),
      iconOnly: !button?.textContent.trim() && !!button?.querySelector("svg")?.getClientRects().length,
      disabled: button?.disabled ?? true,
      hint: wrap?.getAttribute("title") ?? button?.getAttribute("title"),
      alert: document.querySelector(".send-error[role=alert]")?.textContent.trim(),
    };
  })()`);
}

async function assertRetryDenied(cdp, transferId) {
  const prior = await cdp.evaluate('window.__TAURI_INTERNALS__.invoke("transfer_snapshot")');
  const id = JSON.stringify(transferId);
  assert.equal(
    await cdp.evaluate('document.querySelector(".row-action[aria-label=重新发送]") === null'),
    true,
  );
  assert.equal(
    await cdp.evaluate(
      `window.__TAURI_INTERNALS__.invoke("transfer_retry", {transferId: ${id}}).catch(error => error.code)`,
    ),
    "retryDenied",
  );
  assert.deepEqual(
    await cdp.evaluate('window.__TAURI_INTERNALS__.invoke("transfer_snapshot")'),
    prior,
  );
}

async function assertResendLayout(cdp) {
  const original = await cdp.evaluate(`({
    width: window.innerWidth,
    height: window.innerHeight,
    theme: document.querySelector(".app")?.getAttribute("data-theme"),
  })`);
  for (const [width, height] of [
    [320, 400],
    [800, 540],
  ]) {
    await cdp.command("Emulation.setDeviceMetricsOverride", {
      width,
      height,
      deviceScaleFactor: 1,
      mobile: false,
    });
    for (const theme of ["light", "dark"]) {
      await cdp.evaluate(`document.querySelector(".app")?.setAttribute("data-theme", "${theme}")`);
      await twoFrames(cdp);
      const layout = await cdp.evaluate(`(() => {
        const button = document.querySelector('button.row-action[aria-label="重新发送"]');
        const name = button?.parentElement?.querySelector(".device-name");
        const count = document.querySelector(".sidebar-header .count");
        const rows = document.querySelectorAll('ul[aria-label="在线设备"] > li > button.device-row');
        const box = button?.getBoundingClientRect();
        const nameBox = name?.getBoundingClientRect();
        const overlap = !(
          !box ||
          !nameBox ||
          box.bottom <= nameBox.top ||
          box.top >= nameBox.bottom ||
          box.right <= nameBox.left ||
          box.left >= nameBox.right
        );
        return {
          visible: !!button?.getClientRects().length,
          overlap,
          count: count ? Number(count.textContent) : null,
          rows: rows.length,
        };
      })()`);
      assert.equal(layout.visible, true);
      assert.equal(layout.overlap, false);
      assert.equal(layout.count, layout.rows);
    }
  }
  await cdp.command("Emulation.clearDeviceMetricsOverride");
  if (original.theme)
    await cdp.evaluate(
      `document.querySelector(".app")?.setAttribute("data-theme", ${JSON.stringify(original.theme)})`,
    );
}

async function assertResend(fixture, scenario) {
  const { peer, cdp, packets, instanceId, listenPorts, zeroPath } = fixture;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  peer.send("LISTEN");
  const listening = Number(await peer.waitFor("LISTENING", 22_000));
  const peerPort = await transferPortOf(peer.child.pid);
  assert.equal(listening, peerPort);
  listenPorts.set(instanceId, peerPort);
  await peerFound(peer);
  const bPacket = packets.find((packet) => JSON.parse(packet.wire).instanceId === instanceId);
  assert.ok(bPacket, "B announcement");
  const b = JSON.parse(bPacket.wire);
  await until(async () => {
    const page = await readUi(cdp);
    return page.rows.some((row) => row.name === b.displayName) && page;
  }, "A shows B");
  peer.send("NEXT");
  await cdp.evaluate(`document.querySelector(".send-button")?.click()`);
  const pending = await peer.waitFor("PENDING", 22_000);
  peer.send("DECLINE");
  const rejected = await peer.waitFor("REJECTED", 22_000);
  const firstProbe = await until(async () => {
    const probe = await readProbe(cdp);
    return probe?.sends?.[0]?.result ? probe : undefined;
  }, "first send result");
  const old = firstProbe.sends[0].result;
  assert.deepEqual([pending, rejected], [old, old]);
  await until(async () => {
    const text = await cdp.evaluate(
      `document.querySelector(".device-row .row-status")?.textContent.trim()`,
    );
    return text === "对方已拒绝" ? text : undefined;
  }, "declined status");
  const before = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
  assert.deepEqual(
    before.records.map((r) => [r.transferId, r.state]),
    [[old, { kind: "rejected", reason: "declined" }]],
  );
  timeOrigin = await reload(cdp, timeOrigin);
  await until(async () => {
    const button = await readSendButton(cdp);
    return button.disabled === false ? button : undefined;
  }, "send button restored");
  assert.deepEqual((await readProbe(cdp)).transfer.reads, [before]);
  await cdp.evaluate(`document.querySelector(".device-row[aria-pressed=true]")?.click()`);
  await twoFrames(cdp);
  await assertSelection(cdp, undefined);
  await until(async () => {
    const present = await cdp.evaluate(
      `document.querySelector('button.row-action[aria-label="重新发送"]') !== null`,
    );
    return present ? true : undefined;
  }, "resend button");
  await assertResendLayout(cdp);
  if (scenario === "deleted") {
    await rm(zeroPath);
    await cdp.evaluate(
      `document.querySelector('button.row-action[aria-label="重新发送"]').click()`,
    );
    await until(async () => {
      const button = await readSendButton(cdp);
      return button.alert === "无法读取「空.txt」" ? button : undefined;
    }, "missing file error");
    await toggleSettings(cdp, true);
    await chooseLanguage(cdp, "en");
    assert.equal((await readSendButton(cdp)).alert, "Couldn’t read “空.txt”.");
    await chooseLanguage(cdp, "zh-CN");
    await toggleSettings(cdp, false);
    assert.equal((await readSendButton(cdp)).alert, "无法读取「空.txt」");
    const afterError = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
    assert.deepEqual(afterError, before);
    assert.deepEqual((await readProbe(cdp)).changes, []);
    await writeFile(zeroPath, Buffer.alloc(0));
  }
  await cdp.evaluate("window.__discoverySyncProbe.holdNextResend()");
  const beforeHold = (await readProbe(cdp)).resends.length;
  await cdp.evaluate(`document.querySelector('button.row-action[aria-label="重新发送"]').click()`);
  await cdp.evaluate(`document.querySelector('button.row-action[aria-label="重新发送"]').click()`);
  await until(async () => {
    const disabled = await cdp.evaluate(
      `document.querySelector('button.row-action[aria-label="重新发送"]')?.disabled === true`,
    );
    return disabled ? true : undefined;
  }, "resend disabled");
  const held = await readProbe(cdp);
  assert.equal(held.resends.length, beforeHold + 1);
  peer.send("NEXT");
  await cdp.evaluate("window.__discoverySyncProbe.releaseResend()");
  const next = await peer.waitFor("PENDING", 22_000);
  peer.send("ACCEPT");
  await peer.waitFor("RECEIVING", 22_000);
  peer.send("DRAIN");
  const received = await peer.waitFor("RECEIVED", 22_000);
  await until(async () => {
    const text = await cdp.evaluate(
      `document.querySelector(".device-row .row-status")?.textContent.trim()`,
    );
    const gone = await cdp.evaluate(
      `document.querySelector('button.row-action[aria-label="重新发送"]') === null`,
    );
    const alert = (await readSendButton(cdp)).alert;
    return text === "已送达" && gone && !alert ? true : undefined;
  }, "resent delivery");
  const after = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
  const { resends, sends, changes } = await readProbe(cdp);
  assert.deepEqual(sends, []);
  assert.deepEqual(
    resends.map((x) => x.args),
    Array(scenario === "deleted" ? 2 : 1).fill({ transferId: old }),
  );
  assert.notEqual(next, old);
  assert.deepEqual([resends.at(-1).result, received], [next, next]);
  assert.equal(changes[0].sequence, before.sequence + 1);
  assert.equal(changes[0].records[0].state.kind, "connecting");
  for (const s of [...changes, after])
    assert.deepEqual(
      s.records.map((r) => r.transferId),
      [next],
    );
  const [r] = after.records;
  assert.deepEqual(r.peer, before.records[0].peer);
  assert.deepEqual(
    [r.state.kind, r.fileCount, r.transferredBytes, r.totalBytes],
    ["completed", 2, "65539", "65539"],
  );
  await assertSelection(cdp, undefined);
  await assertRetryDenied(cdp, old);
  await assertRetryDenied(cdp, next);
  timeOrigin = await reload(cdp, timeOrigin);
  await until(async () => {
    const text = await cdp.evaluate(
      `document.querySelector(".device-row .row-status")?.textContent.trim()`,
    );
    return text === "已送达" ? text : undefined;
  }, "restored completed status");
}

// Only the --send fixture intercepts text commands. No test needs the host clipboard.
function installTextFixture() {
  const fetch = window.fetch.bind(window);
  const calls = [];
  const replies = [];
  window.textFixture = { calls, replies };
  window.fetch = (input, init) => {
    const command = typeof input === "string" && input.split("/").at(-1);
    if (
      !/^transfer_(read_clipboard|send_clipboard|send_text|accept_text|copy_text)$/u.test(command)
    )
      return fetch(input, init);
    calls.push([command, JSON.parse(init.body)]);
    return new Promise((resolve) => {
      replies.push((value) =>
        resolve(
          new Response(JSON.stringify(value), {
            headers: {
              "Content-Type": "application/json",
              "Tauri-Response": value.code ? "error" : "ok",
            },
          }),
        ),
      );
    });
  };
}

async function exerciseTextEditor(peer) {
  const { calls, replies } = window.textFixture;
  const query = (selector) => document.querySelector(selector);
  const settle = () =>
    new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
  function check(ok, description) {
    if (!ok) throw new Error(description);
  }
  const editor = () => query("dialog[open] textarea");
  const submit = () => query("dialog[open] .send-button");
  const input = (text) => {
    const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set;
    set.call(editor(), text);
    editor().dispatchEvent(new InputEvent("input", { bubbles: true }));
  };
  const key = (key, options = {}) =>
    editor().dispatchEvent(
      new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...options }),
    );
  const [edit, direct] = document.querySelectorAll(".send-wrap button");
  const open = async () => {
    const count = calls.length;
    edit.focus();
    edit.click();
    edit.click();
    await settle();
    check(editor() && editor() === document.activeElement, "initial editor focus");
    check(
      calls.length === count + 1 && calls.at(-1)[0] === "transfer_read_clipboard",
      "one read per draft",
    );
    check(submit().disabled && !editor().value, "empty draft");
    check(query(".transfers-button").disabled && direct.disabled, "blocked background");
    return replies.at(-1);
  };
  const twin = { ...peer, deviceId: "A".repeat(52) };
  let sequence = 1_000_000;
  const emit = async (type, snapshot) => {
    window.dispatchEvent(new CustomEvent(type, { detail: { ...snapshot, sequence: ++sequence } }));
    await settle();
  };
  const peers = (peers) =>
    emit("discovery-changed", {
      peers,
      localName: "Local",
      localPlatform: "windows",
      status: { kind: "running" },
    });
  const queue = (...records) => emit("transfers-changed", { records });
  const request = (transferId) => ({
    transferId,
    peer: twin,
    kind: "text",
    direction: "receive",
    state: { kind: "waiting" },
    startedAt: Date.now(),
    totalBytes: "3",
    transferredBytes: "0",
    pending: { expiresAt: Date.now() + 60_000 },
  });
  const first = await open();
  check(key("Enter") && key("v", { ctrlKey: true }), "plain Enter and paste remain native");
  key("Escape");
  await settle();
  check(!query("dialog[open]") && document.activeElement === edit, "cancel returns focus");
  const second = await open();
  first("stale");
  await settle();
  check(!editor().value && submit().disabled, "previous read ignored");
  input("甲🙂\n");
  await settle();
  check(query("dialog").textContent.includes("8 B / 1 MiB"), "UTF-8 metric");
  input("");
  second("late");
  await settle();
  check(!editor().value && submit().disabled, "latePrefill after deleting input");
  query("dialog .ghost-button").click();
  await settle();
  check(calls.length === 2, "cancel must not submit");

  for (const [code, expected] of [
    ["noClipboardText", "剪贴板中没有纯文本"],
    ["clipboardReadFailed", "无法读取剪贴板"],
    ["textTooLarge", "文本超过 1 MiB"],
  ]) {
    const read = await open();
    read({ code });
    await settle();
    check(!editor().value && query("dialog [role=alert]")?.textContent.includes(expected), code);
    input(" ");
    await settle();
    check(!submit().disabled, "manual input after failed prefill");
    key("Escape");
    await settle();
  }
  const prefill = await open();
  prefill(" \t甲\n");
  await settle();
  check(editor().value === " \t甲\n" && !submit().disabled, "preserve prefill whitespace");
  const limit = "🙂".repeat(262_144);
  input(limit);
  await settle();
  check(!submit().disabled, "exactly 1 MiB");
  input(`${limit}!`);
  await settle();
  check(submit().disabled && query("dialog [data-over=true]"), "over 1 MiB");
  key("Enter", { ctrlKey: true });
  input("  \n");
  await settle();
  key("Enter", { ctrlKey: true, isComposing: true });
  key("Enter", { ctrlKey: true, repeat: true });
  check(calls.length === 6, "ignore IME, key repeat and oversized text");
  await peers([peer, twin]);
  document.querySelectorAll(".device-row")[1].click();
  await settle();
  check(
    query(".device-row[aria-pressed=true]").dataset.deviceId === twin.deviceId,
    "switch to namesake",
  );
  editor().setSelectionRange(1, 3);
  const text = request("incoming");
  const file = {
    ...request("file"),
    kind: "files",
    fileCount: 1,
    firstFileName: "a",
    acceptedCount: null,
    pending: { expiresAt: Date.now() + 60_000, files: [{ name: "a", size: "3", index: 7 }] },
  };
  await queue(text, file);
  check(
    !editor() && query(".text-offer") && document.querySelectorAll("dialog[open]").length === 1,
    "offer preempts draft",
  );
  query('dialog button[aria-label="接收并查看"]').click();
  await queue(file);
  check(query(".text-offer") && !editor(), "receiving outlives pending");
  replies.at(-1)({ kind: "view", text: "乙", copyFailed: false });
  await settle();
  check(
    query(".read-content")?.textContent === "乙" && query(".transfers-button").disabled,
    "view before queued file",
  );
  query("dialog .text-foot button").click();
  await settle();
  check(query(".receive-file") && !editor(), "queued file before draft");
  await queue();
  check(
    editor() === document.activeElement &&
      editor().value === "  \n" &&
      editor().selectionStart === 1 &&
      editor().selectionEnd === 3,
    "restore draft selection",
  );
  key("Enter", { ctrlKey: true });
  key("Enter", { ctrlKey: true });
  submit().click();
  const pending = replies.at(-1);
  await queue(request("interrupt"));
  pending("00000000-0000-0000-0000-000000000001");
  await settle();
  check(query(".text-offer"), "send success leaves offer active");
  await queue();
  check(!query("dialog[open]") && document.activeElement === edit, "discard submitted draft");
  const sent = calls.filter(([key]) => key === "transfer_send_text").map(([, args]) => args);
  check(calls.length === 8, "no redundant IPC after resume");

  const read = await open();
  await peers([peer]);
  read("保留");
  await settle();
  submit().click();
  submit().click();
  await queue(request("next"));
  replies.at(-1)({ code: "peerOffline" });
  await settle();
  check(!editor(), "failed send must not replace the offer");
  await queue();
  check(
    editor().value === "保留" && query("dialog [role=alert]").textContent.includes("对方不在线"),
    "retain failed draft",
  );
  key("Escape");
  await settle();
  check(
    document.activeElement.matches(".device-row, .sidebar-toggle, .peers button"),
    "offline focus fallback",
  );
  check(
    calls.length === 10 && calls.at(-1)[1].deviceId === twin.deviceId,
    "offline target remains locked",
  );
  query(".device-row").click();
  await settle();
  direct.click();
  direct.click();
  await settle();
  check(calls.length === 11 && direct.disabled && !query("dialog[open]"), "direct send once");
  replies.at(-1)({ code: "noClipboardText" });
  await settle();
  check(
    query(".send-error")?.textContent === "剪贴板中没有纯文本" && !direct.disabled,
    "direct failure unlocks",
  );
  edit.focus();
  await queue(request("focus"));
  await queue();
  check(document.activeElement === edit, "restore focused toolbar button after offer");
  query(".device-row").focus();
  await queue(request("offline"));
  await peers([]);
  await queue();
  check(
    document.activeElement === query(".sidebar-toggle"),
    "focus fallback when last peer leaves",
  );
  await peers([peer]);
  return {
    sent,
    direct: calls.at(-1),
    reads: calls.filter(([cmd]) => cmd === "transfer_read_clipboard").length,
  };
}

async function assertTextSend(cdp, peer) {
  const result = await cdp.evaluate(`(${exerciseTextEditor.toString()})(${JSON.stringify(peer)})`);
  assert.deepEqual(result.sent, [{ deviceId: peer.deviceId, text: "  \n" }], "lockedTarget");
  assert.deepEqual(result.direct, ["transfer_send_clipboard", { deviceId: peer.deviceId }]);
  assert.equal(result.reads, 7);
  await toggleSettings(cdp, true);
  await chooseLanguage(cdp, "en");
  await toggleSettings(cdp, false);
  assert.equal((await readSendButton(cdp)).alert, "There’s no plain text on the clipboard.");
  assert.deepEqual(
    await cdp.evaluate('[...document.querySelectorAll(".send-wrap button")].map(b => b.ariaLabel)'),
    ["Send text", "Send clipboard text", "Send files"],
  );
  console.log("Text editor, lockedTarget, interruption, clipboard and language checks passed");
}

async function assertSend(fixture, scenario) {
  const { peer, cdp, packets, instanceId, listenPorts } = fixture;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false); (${installTextFixture.toString()})()`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  if (scenario === "files") {
    peer.send("LISTEN");
    const listening = Number(await peer.waitFor("LISTENING", 22_000));
    const peerPort = await transferPortOf(peer.child.pid);
    assert.equal(listening, peerPort);
    listenPorts.set(instanceId, peerPort);
  } else {
    peer.send("GO");
  }
  await peerFound(peer);
  const bPacket = packets.find((packet) => JSON.parse(packet.wire).instanceId === instanceId);
  assert.ok(bPacket, "B announcement");
  const b = JSON.parse(bPacket.wire);
  await until(async () => {
    const page = await readUi(cdp);
    return page.rows.some((row) => row.name === b.displayName) && page;
  }, "A shows B");
  await pressKey(cdp, "Escape", 27);
  await twoFrames(cdp);
  const button = await readSendButton(cdp);
  assert.equal(button.label, "发送文件");
  assert.equal(button.iconOnly, true);
  assert.equal(button.disabled, true);
  assert.equal(button.hint, "先在扫描图或列表中选择设备，也可以把文件直接拖到设备上");
  const actions = await cdp.evaluate(`[...document.querySelectorAll(".send-wrap button")].map(b => {
    const svg = b.querySelector("svg");
    return [b.ariaLabel, b.disabled, b.textContent, svg?.dataset.icon, svg?.clientWidth, svg?.clientHeight];
  })`);
  assert.deepEqual(actions, [
    ["发送文本", true, "", "TextTIcon", 18, 18],
    ["发送剪贴板文本", true, "", "ClipboardTextIcon", 18, 18],
    ["发送文件", true, "", "PaperPlaneTiltIcon", 18, 18],
  ]);
  await cdp.evaluate(`document.querySelector(".device-row")?.focus()`);
  if (scenario === "files") {
    peer.send("NEXT");
  }
  if (scenario === "cancel") {
    await cdp.evaluate("window.__discoverySyncProbe.holdNextSend()");
  }
  await pressKey(cdp, "Enter", 13);
  for (const [index, tip] of ["发送文本…", "直接发送剪贴板文本", "发送文件…"].entries()) {
    await pressKey(cdp, "Tab", 9);
    await twoFrames(cdp);
    assert.deepEqual(
      await cdp.evaluate(`[
      document.activeElement.ariaLabel,
      document.querySelector(".send-wrap [role=tooltip]")?.textContent,
      window.textFixture.calls.length
    ]`),
      [actions[index][0], `${tip} · ${b.displayName}`, 0],
    );
  }
  await pressKey(cdp, "Enter", 13);
  const firstProbe = await until(async () => {
    const probe = await readProbe(cdp);
    return probe?.sends?.length ? probe : undefined;
  }, "first send command");
  assert.equal(firstProbe.sends.length, 1);
  assert.deepEqual(firstProbe.sends[0].args, { deviceId: b.deviceId });
  if (scenario === "cancel") {
    await cdp.evaluate(`document.querySelector(".send-button")?.click()`);
    await twoFrames(cdp);
    const held = await readProbe(cdp);
    assert.equal(held.sends.length, 1);
    await cdp.evaluate("window.__discoverySyncProbe.releaseSend()");
  }
  if (scenario === "cancel" || scenario === "no-port" || scenario === "folder") {
    await until(async () => {
      const probe = await readProbe(cdp);
      return probe.sends[0].result !== undefined || probe.sends[0].error !== undefined
        ? probe
        : undefined;
    }, "send command finished");
    const snapshot = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
    assert.deepEqual(snapshot, { sequence: 0, records: [] });
    const buttonAfter = await readSendButton(cdp);
    assert.equal(buttonAfter.disabled, false);
    const probe = await readProbe(cdp);
    if (scenario === "cancel")
      assert.deepEqual([probe.sends[0].result, buttonAfter.alert], [null, undefined]);
    if (scenario === "cancel") await assertTextSend(cdp, b);
    if (scenario === "no-port") assert.equal(buttonAfter.alert, "对方不在线，或对方版本不支持接收");
    if (scenario === "folder") assert.equal(buttonAfter.alert, "暂不支持发送文件夹");
    if (scenario === "no-port" || scenario === "folder") await assertSendErrorLayout(cdp);
    return;
  }
  const readRowStatus = () =>
    cdp.evaluate(`document.querySelector(".device-row .row-status")?.textContent.trim()`);
  const first =
    firstProbe.sends[0].result ??
    (await until(async () => (await readProbe(cdp)).sends[0].result, "first send result"));
  const firstPendingId = await peer.waitFor("PENDING", 22_000);
  const waiting = await until(async () => {
    const text = await readRowStatus();
    return text === "等待对方确认" ? text : undefined;
  }, "waiting status");
  assert.equal(waiting, "等待对方确认");
  peer.send("ACCEPT");
  await peer.waitFor("RECEIVING", 22_000);
  const sending = await until(async () => {
    const text = await readRowStatus();
    return /^↑ (?:99|100)%$/u.test(text ?? "") ? text : undefined;
  }, "sending percent");
  assert.match(sending, /^↑ (?:99|100)%$/u);
  peer.send("DRAIN");
  const receivedId = await peer.waitFor("RECEIVED", 22_000);
  const doneStatus = await until(async () => {
    const text = await readRowStatus();
    return text === "已送达" ? text : undefined;
  }, "completed status");
  timeOrigin = await reload(cdp, timeOrigin);
  const restored = await until(async () => {
    const text = await readRowStatus();
    return text === "已送达" ? text : undefined;
  }, "restored completed status");
  peer.send("NEXT");
  await cdp.evaluate(`document.querySelector(".send-button")?.click()`);
  const secondPendingId = await peer.waitFor("PENDING", 22_000);
  peer.send("DECLINE");
  const rejectedId = await peer.waitFor("REJECTED", 22_000);
  const refused = await until(async () => {
    const text = await readRowStatus();
    return text === "对方已拒绝" ? text : undefined;
  }, "declined status");
  assert.deepEqual([doneStatus, restored, refused], ["已送达", "已送达", "对方已拒绝"]);
  const done = await until(async () => {
    const probe = await readProbe(cdp);
    return probe.sends.length === 1 && probe.sends[0].result ? probe : undefined;
  }, "second send finished");
  assert.equal(done.transfer.reads.length, 1);
  assert.equal(done.transfer.nativeListens, 0);
  const second = done.sends[0].result;
  assert.deepEqual([first, second], [firstPendingId, secondPendingId]);
  assert.deepEqual([first, second], [receivedId, rejectedId]);
  assert.notEqual(first, second);
  const snapshot = await until(async () => {
    const current = await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
    return current.records.length === 2 &&
      current.records[0].state.kind === "completed" &&
      current.records[1].state.kind === "rejected"
      ? current
      : undefined;
  }, "two terminal send records");
  const records = snapshot.records;
  assert.deepEqual(
    records.map((r) => r.transferId),
    [first, second],
  );
  assert.deepEqual(
    records.map((r) => r.state),
    [{ kind: "completed" }, { kind: "rejected", reason: "declined" }],
  );
  assert.deepEqual(
    [
      records[0].fileCount,
      records[0].firstFileName,
      records[0].transferredBytes,
      records[0].totalBytes,
    ],
    [2, "样本.bin", "65539", "65539"],
  );
  assert.deepEqual(records[0].peer, rowOf(b));
  assert.deepEqual(
    records.map((r) => r.acceptedCount),
    [2, null],
  );
}

async function withTransferPair(variant, prepareFiles, verify, { monitorA = false } = {}) {
  assert.ok(["debug-exe", "release"].includes(variant), `pair variant ${variant}`);
  const vite = await tcpListeners(devPort);
  if (variant === "release") assert.deepEqual(vite, [], `TCP ${devPort} already occupied`);
  else assert.ok(vite.length, `Vite ${devPort} is not listening`);
  const temp = await realpath(tmpdir());
  const prefix = "local-first-t04-pair-";
  const observers = [];
  const sides = [];
  let port;
  let failure;
  const cleanupErrors = [];
  async function observeNetwork() {
    const observer = createSocket({ type: "udp4", reuseAddr: true });
    observers.push(observer);
    const bound = await bind(observer, "0.0.0.0");
    const goodbyes = [];
    const packets = recordAnnouncements(observer, bound, goodbyes);
    observer.addMembership(group, loopback);
    return { port: bound, packets };
  }
  async function launchSide(label) {
    const profile = await mkdtemp(join(temp, `${prefix}${label}-`));
    const side = { profile, label };
    sides.push(side);
    const sourceDir = join(profile, "source");
    const downloads = join(profile, "downloads");
    await mkdir(sourceDir);
    await mkdir(downloads);
    const files = await prepareFiles(label, sourceDir);
    const debugPort = await freeDebugPort();
    const extra = {};
    if (verify === verifyTextPair) {
      extra.TEMP = extra.TMP = join(profile, "temp");
      await mkdir(extra.TEMP);
    }
    if (monitorA && label === "A") {
      side.statePath = join(profile, "network-state");
      extra[networkStateFile] = side.statePath;
      await replaceNetworkState(side.statePath, `online ${port} 0`);
    }
    const app = launchDesktop(
      profile,
      debugPort,
      {
        [discoveryPort]: String(port),
        LOCAL_FIRST_DOWNLOAD_DIR: downloads,
        ...extra,
      },
      variant,
      JSON.stringify(files),
    );
    Object.assign(side, { app, downloads, files, debugPort });
    const timeout = variant === "release" ? 30_000 : 60_000;
    side.cdp = await attach(app, debugPort, { timeout });
    side.pid = app.desktop.pid;
    side.transferPort = await transferPortOf(side.pid);
    await access(join(profile, "identity-a", "ed25519.pk8"));
    return side;
  }
  try {
    const network = await observeNetwork();
    port = network.port;
    const { packets } = network;
    const a = await launchSide("A");
    const b = await launchSide("B");
    for (const side of [a, b]) {
      const packet = await until(() => {
        return packets.find((entry) => JSON.parse(entry.wire).transferPort === side.transferPort);
      }, `${side.label} announcement with transfer port`);
      side.device = packet.device;
      await assertSingleEndpoint(side.pid, port, side.label);
    }
    for (const [self, other] of [
      [a, b],
      [b, a],
    ]) {
      const timeOrigin = await self.cdp.evaluate("performance.timeOrigin");
      const snapshot = await until(async () => {
        const current = await readSnapshot(self.cdp);
        return current.peers?.length === 1 ? current : undefined;
      }, `${self.label} sees only the other desktop`);
      assert.deepEqual(snapshot.peers, [rowOf(other.device)]);
      await observeRendered(self.cdp, timeOrigin, [rowOf(other.device)]);
    }
    await verify({ a, b, port, until });
  } catch (error) {
    failure = error;
  } finally {
    for (const side of sides) side.cdp?.close();
    const results = await Promise.allSettled([
      ...sides.map((side) =>
        side.app ? stopAcceptanceDesktop(side.app, side.label) : Promise.resolve(),
      ),
      ...observers.map(closeSocket),
    ]);
    cleanupErrors.push(
      ...results.filter(({ status }) => status === "rejected").map(({ reason }) => reason),
    );
    for (const side of sides) {
      try {
        if (side.pid) {
          const leftover = await ipv4ListenersFor(side.pid);
          assert.deepEqual(leftover, [], `${side.label} TCP listeners after cleanup`);
        }
        await removeProfile(side.profile, temp, prefix);
      } catch (error) {
        cleanupErrors.push(error);
      }
    }
  }
  if (cleanupErrors.length) {
    const cleanupError = new AggregateError(cleanupErrors, "pair fixture cleanup failed");
    if (!failure) throw cleanupError;
    console.error(cleanupError);
  }
  if (failure) throw failure;
}

const readTransferSnapshot = (cdp) =>
  cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
const readRowText = (cdp) =>
  cdp.evaluate(`document.querySelector(".device-row .row-status")?.textContent.trim()`);

async function assertDownloads(downloads, published) {
  const expected = new Map([
    ["样本.bin", "old0"],
    ["样本 (1).bin", "old1"],
  ]);
  if (published) expected.set("完成.bin", "done");
  assert.deepEqual((await readdir(downloads)).sort(), [...expected.keys()].sort());
  for (const [name, text] of expected)
    assert.deepEqual(await readFile(join(downloads, name)), Buffer.from(text));
}

async function waitDownloads(downloads, published) {
  await until(async () => {
    try {
      await assertDownloads(downloads, published);
      return true;
    } catch {
      return undefined;
    }
  }, "download directory");
}

async function listenCancelPeer(fixture) {
  const { peer, cdp, packets, instanceId, listenPorts } = fixture;
  peer.send("CANCEL_LISTEN");
  const listening = Number(await peer.waitFor("LISTENING", 22_000));
  const peerPort = await transferPortOf(peer.child.pid);
  assert.equal(listening, peerPort);
  listenPorts.set(instanceId, peerPort);
  await peerFound(peer);
  const bPacket = packets.find((packet) => JSON.parse(packet.wire).instanceId === instanceId);
  assert.ok(bPacket, "B announcement");
  const b = JSON.parse(bPacket.wire);
  assert.equal(b.transferPort, peerPort);
  await until(async () => {
    const snapshot = await readSnapshot(cdp);
    return snapshot.peers?.some((entry) => entry.deviceId === b.deviceId) ? snapshot : undefined;
  }, "A sees B");
  peer.send("SNAPSHOT");
  const peerSnapshot = JSON.parse(await peer.waitFor("SNAPSHOT"));
  const a = JSON.parse((await until(() => packets[0], "A announcement")).wire);
  assert.ok(
    peerSnapshot.peers?.some((entry) => entry.deviceId === a.deviceId),
    "B sees A",
  );
  return { a, b };
}

async function startSend(fixture, hold) {
  const { peer, cdp } = fixture;
  if (!fixture.cancelReady) {
    await listenCancelPeer(fixture);
    fixture.cancelReady = true;
  }
  await until(async () => {
    const disabled = await cdp.evaluate(
      `document.querySelector(".radar-header .send-button")?.disabled`,
    );
    return disabled === false ? true : undefined;
  }, "send button enabled");
  await cdp.evaluate(`document.querySelector(".radar-header .send-button")?.click()`);
  const id = await peer.waitFor("CANCEL_PENDING", 22_000);
  assert.match(id, uuid);
  await until(async () => {
    const record = (await readTransferSnapshot(cdp)).records.find(
      (entry) => entry.transferId === id,
    );
    return record?.direction === "send" && record.state.kind === "waiting" ? record : undefined;
  }, "A send waiting");
  if (hold) {
    peer.send(`CANCEL_HOLD ${id}`);
    assert.equal(await peer.waitFor("CANCEL_BLOCKED", 22_000), id);
    await until(async () => {
      const record = (await readTransferSnapshot(cdp)).records.find(
        (entry) => entry.transferId === id,
      );
      return record?.state.kind === "sending" &&
        record.transferredBytes === "65536" &&
        record.totalBytes === "65536"
        ? record
        : undefined;
    }, "A send blocked at full size");
  }
  return id;
}

async function startReceive(fixture, accept) {
  const { peer, cdp, downloads } = fixture;
  if (!fixture.cancelReady) {
    await listenCancelPeer(fixture);
    fixture.cancelReady = true;
  }
  peer.send("CANCEL_OFFER");
  const id = await peer.waitFor("CANCEL_SENT", 22_000);
  assert.match(id, uuid);
  await until(async () => {
    const record = (await readTransferSnapshot(cdp)).records.find(
      (entry) => entry.transferId === id,
    );
    const dialog = await readReceiveDialog(cdp);
    return record?.pending && dialog.dialogCount === 1 ? record : undefined;
  }, "A pending receive");
  if (accept) {
    await clickButton(cdp, "接收");
    await until(async () => {
      const record = (await readTransferSnapshot(cdp)).records.find(
        (entry) => entry.transferId === id,
      );
      return record?.state.kind === "receiving" ? record : undefined;
    }, "A receiving");
    await until(async () => {
      try {
        assert.deepEqual(await readFile(join(downloads, "完成.bin")), Buffer.from("done"));
        return true;
      } catch {
        return undefined;
      }
    }, "published first file");
    const part = await until(async () => {
      const names = await readdir(downloads);
      return names.find((name) => name.startsWith(`.${id}-1-`) && name.endsWith(".lfpart"));
    }, "unfinished second file");
    assert.equal((await readFile(join(downloads, part))).length, 65536);
    assert.equal((await readdir(downloads)).includes("未完.bin"), false);
  }
  return id;
}

async function rejectCancel(cdp, id) {
  const before = await readTransferSnapshot(cdp);
  assert.equal(
    await cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_cancel",
  {transferId:${JSON.stringify(id)}}).catch(error => error.code)`),
    "cancelDenied",
  );
  const after = await readTransferSnapshot(cdp);
  assert.deepEqual(after, before);
}

async function waitCancelEnd(peer) {
  return JSON.parse(await peer.waitFor("CANCEL_END", 22_000));
}

async function assertPeerCancel(fixture, id, side, reason, checkRow = true) {
  const { peer, cdp } = fixture;
  const end = await waitCancelEnd(peer);
  assert.deepEqual(end, { id, by: side, reason });
  const record = await until(async () => {
    const current = (await readTransferSnapshot(cdp)).records.find(
      (entry) => entry.transferId === id,
    );
    return current?.state.kind === "cancelled" ? current : undefined;
  }, "A cancelled record");
  assert.deepEqual(record.state, { kind: "cancelled", by: "peer", reason });
  assert.equal("pending" in record, false);
  if (checkRow) {
    const rowText = await until(async () => {
      const text = await readRowText(cdp);
      return text === (reason === "shutdown" ? "对方已退出" : "对方已取消") ? text : undefined;
    }, "A cancel row");
    assert.equal(rowText, reason === "shutdown" ? "对方已退出" : "对方已取消");
  }
  return record;
}

async function assertCancel(fixture, scenario) {
  const { app, peer, cdp, packets, goodbyes, downloads, desktopPid, startPeer } = fixture;
  await cdp.command("Page.enable");
  if (scenario === "withdraw") {
    const head = await startReceive(fixture, false);
    assert.equal(
      await cdp.evaluate(`document.querySelectorAll("button.row-action[data-act=cancel]").length`),
      0,
    );
    const next = await startReceive(fixture, false);
    const pending = (await readTransferSnapshot(cdp)).records.filter((record) => record.pending);
    assert.deepEqual(
      pending.map((record) => record.transferId),
      [head, next],
    );
    await rejectCancel(cdp, "00000000-0000-0000-0000-000000000000");
    await rejectCancel(cdp, head);
    peer.send(`CANCEL_USER ${head}`);
    await assertPeerCancel(fixture, head, "sender", "user", false);
    await assert.rejects(respond(cdp, head, []));
    const afterHead = (await readTransferSnapshot(cdp)).records.filter((record) => record.pending);
    assert.deepEqual(
      afterHead.map((record) => [record.transferId, record.pending.expiresAt]),
      [[next, pending[1].pending.expiresAt]],
    );
    const dialog = await readReceiveDialog(cdp);
    assert.deepEqual([dialog.dialogCount, dialog.queueHint], [1, undefined]);
    await rejectCancel(cdp, head);
    peer.send(`CANCEL_USER ${next}`);
    await assertPeerCancel(fixture, next, "sender", "user");
    const lastDialog = await readReceiveDialog(cdp);
    const toast = await cdp.evaluate(
      `document.querySelector(".receive-toast")?.textContent.trim()`,
    );
    const rowText = await readRowText(cdp);
    assert.deepEqual([lastDialog.dialogCount, toast, rowText], [0, undefined, "对方已取消"]);
    await waitDownloads(downloads, false);
    return;
  }
  if (scenario === "peer-send") {
    const id = await startReceive(fixture, true);
    peer.send(`CANCEL_USER ${id}`);
    await assertPeerCancel(fixture, id, "sender", "user");
    await waitDownloads(downloads, true);
    return;
  }
  if (scenario === "peer-receive") {
    const id = await startSend(fixture, true);
    peer.send(`CANCEL_USER ${id}`);
    await assertPeerCancel(fixture, id, "receiver", "user");
    await waitDownloads(downloads, false);
    return;
  }
  if (scenario === "peer-exit") {
    const id = await startReceive(fixture, true);
    const b = JSON.parse(
      packets.find((packet) => JSON.parse(packet.wire).instanceId === fixture.instanceId).wire,
    );
    peer.send("CANCEL_SHUTDOWN");
    await assertPeerCancel(fixture, id, "sender", "shutdown", false);
    await until(
      () => goodbyes.some((packet) => JSON.parse(packet.wire).instanceId === fixture.instanceId),
      "B goodbye",
    );
    await until(async () => {
      const page = await readUi(cdp);
      return page.rows.length === 0 ? page : undefined;
    }, "B removed from sidebar");
    const kept = (await readTransferSnapshot(cdp)).records.find((entry) => entry.transferId === id);
    assert.deepEqual(kept.state, { kind: "cancelled", by: "peer", reason: "shutdown" });
    assert.equal(await peer.waitFor("CANCEL_STOPPED", 22_000), "");
    await stopProcess(peer, `B ${peer.child.pid}`, () => peer.send("STOP"));
    const restarted = startPeer();
    const waiting = await restarted.waitFor("WAITING");
    assert.match(waiting, uuid);
    restarted.send("GO");
    const found = await peerFound(restarted);
    assert.equal(found.snapshot.localName, b.displayName);
    await until(async () => {
      const snapshot = await readSnapshot(cdp);
      return snapshot.peers?.some((entry) => entry.deviceId === b.deviceId) ? snapshot : undefined;
    }, "B reappeared");
    const rowText = await until(async () => {
      const text = await readRowText(cdp);
      return text === "对方已退出" ? text : undefined;
    }, "shutdown row after reappear");
    assert.equal(rowText, "对方已退出");
    await waitDownloads(downloads, true);
    fixture.peer = restarted;
    return;
  }
  if (scenario === "desktop-exit") {
    const sendId = await startSend(fixture, true);
    const receiveId = await startReceive(fixture, true);
    cdp.close();
    fixture.cdp = undefined;
    const closed = await updateOwnedProcesses([app.desktop], "close");
    assert.ok(closed[0]?.changed, `close native A window ${app.desktop.pid}`);
    await until(() => app.exit, "A exit");
    assert.equal(app.exit.code, 0);
    await until(
      () =>
        goodbyes.some(
          (packet) => JSON.parse(packet.wire).instanceId === JSON.parse(packets[0].wire).instanceId,
        ),
      "A goodbye",
    );
    assert.deepEqual(await ipv4ListenersFor(desktopPid), []);
    const ends = new Map();
    for (let i = 0; i < 2; i += 1) {
      const end = await waitCancelEnd(peer);
      assert.equal(ends.has(end.id), false);
      ends.set(end.id, end);
    }
    assert.equal(ends.size, 2);
    assert.deepEqual(ends.get(sendId), { id: sendId, by: "sender", reason: "shutdown" });
    assert.deepEqual(ends.get(receiveId), { id: receiveId, by: "receiver", reason: "shutdown" });
    await assertDownloads(downloads, true);
    return;
  }
  if (["send-wait", "send-live", "receive-live", "both"].includes(scenario)) {
    await assertSidebarCancel(fixture, scenario);
    return;
  }
  throw new Error(`unknown cancel scenario ${scenario}`);
}

async function readCancelButton(cdp) {
  return cdp.evaluate(`(() => {
    const button = document.querySelector("button.row-action[data-act=cancel]");
    if (!button) return null;
    return {
      title: button.title,
      ariaLabel: button.getAttribute("aria-label"),
      disabled: button.disabled,
    };
  })()`);
}

async function assertCancelLayout(cdp) {
  const viewports = [
    [800, 540],
    [320, 400],
  ];
  const originalTheme = await cdp.evaluate(`document.querySelector(".app")?.dataset.theme`);
  try {
    for (const [width, height] of viewports) {
      await cdp.command("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await twoFrames(cdp);
      for (const theme of ["light", "dark"]) {
        await setTheme(cdp, theme);
        assert.equal((await readUi(cdp)).rows.length, 1);
        const layout = await cdp.evaluate(`(() => {
          const button = document.querySelector("button.row-action[data-act=cancel]");
          const row = document.querySelector(".device-row");
          const list = document.querySelector(".sidebar-devices");
          if (!button || !row || !list) return { visible: false };
          const visible = !!button.getClientRects().length && getComputedStyle(button).visibility === "visible";
          const buttonBox = button.getBoundingClientRect();
          const rowBox = row.getBoundingClientRect();
          const besideRow = buttonBox.left >= rowBox.right &&
            buttonBox.top >= rowBox.top && buttonBox.bottom <= rowBox.bottom;
          const overflow = list.scrollWidth > list.clientWidth + 1;
          return { visible, besideRow, overflow };
        })()`);
        assert.ok(layout.visible && layout.besideRow && !layout.overflow);
      }
    }
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
    await setTheme(cdp, originalTheme);
  }
}

async function assertSidebarCancel(fixture, scenario) {
  const { peer, cdp, downloads } = fixture;
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  const ids = [];
  const expectedRoles = [];
  let label = "取消发送";
  let published = false;
  if (scenario === "send-wait") {
    ids.push(await startSend(fixture, false));
    expectedRoles.push([ids[0], "sender"]);
  } else if (scenario === "send-live") {
    ids.push(await startSend(fixture, true));
    expectedRoles.push([ids[0], "sender"]);
  } else if (scenario === "receive-live") {
    ids.push(await startReceive(fixture, true));
    expectedRoles.push([ids[0], "receiver"]);
    label = "取消接收";
    published = true;
  } else {
    ids.push(await startSend(fixture, true));
    ids.push(await startReceive(fixture, true));
    expectedRoles.push([ids[0], "sender"], [ids[1], "receiver"]);
    label = "取消收发";
    published = true;
  }
  await assertSelection(cdp, 0);
  const button = await until(() => readCancelButton(cdp), "cancel button");
  assert.deepEqual([button.title, button.ariaLabel, button.disabled], [label, label, false]);
  if (scenario === "send-wait") await assertCancelLayout(cdp);
  if (scenario === "send-wait") {
    await cdp.evaluate("window.__discoverySyncProbe.holdNextCancel()");
    await cdp.evaluate(`document.querySelector("button.row-action[data-act=cancel]")?.click()`);
    await cdp.evaluate(`document.querySelector("button.row-action[data-act=cancel]")?.click()`);
    await until(async () => {
      const current = await readCancelButton(cdp);
      const probe = await readProbe(cdp);
      return current?.disabled && probe.cancels.length === 1 ? true : undefined;
    }, "held cancel click");
    await cdp.evaluate("window.__discoverySyncProbe.releaseCancel()");
  } else {
    await cdp.evaluate(`document.querySelector("button.row-action[data-act=cancel]")?.click()`);
  }
  await until(
    async () => ((await readRowText(cdp)) === "已取消" ? true : undefined),
    "local cancel row",
  );
  assert.deepEqual(
    (await readProbe(cdp)).cancels.map((entry) => entry.transferId).sort(),
    [...ids].sort(),
  );
  const cancelButtonCount = await cdp.evaluate(
    `document.querySelectorAll("button.row-action[data-act=cancel]").length`,
  );
  assert.deepEqual([await readRowText(cdp), cancelButtonCount], ["已取消", 0]);
  await assertSelection(cdp, 0);
  const ends = new Map();
  for (let i = 0; i < ids.length; i += 1) {
    const end = await waitCancelEnd(peer);
    assert.equal(ends.has(end.id), false);
    ends.set(end.id, end);
  }
  const records = (await readTransferSnapshot(cdp)).records;
  for (const [id, by] of expectedRoles) {
    assert.deepEqual(ends.get(id), { id, by, reason: "user" });
    assert.deepEqual(records.find((record) => record.transferId === id).state, {
      kind: "cancelled",
      by: "local",
      reason: "user",
    });
    await rejectCancel(cdp, id);
  }
  if (published) await waitDownloads(downloads, true);
  else await waitDownloads(downloads, false);
}

async function assertProgressUi(fixture) {
  const { cdp } = fixture;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  await until(async () => {
    const probe = await readProbe(cdp);
    return probe?.transfer?.reads?.length === 1 ? probe : undefined;
  }, "first transfer snapshot");
  await progressFrames({
    cdp,
    discovery: await readSnapshot(cdp),
    transfers: (await readProbe(cdp)).transfer.reads[0],
    twoFrames,
    until,
  });
  const transfer = (await readProbe(cdp)).transfer;
  assert.deepEqual(transfer.active, [1, 1]);
  assert.equal(transfer.reads.length, 1);
  assert.equal(transfer.nativeListens, 0);
}

async function assertProgressDuplex(fixture) {
  const { peer, cdp, packets, instanceId, listenPorts, downloads } = fixture;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  peer.send("LISTEN");
  const listening = Number(await peer.waitFor("LISTENING", 22_000));
  const peerPort = await transferPortOf(peer.child.pid);
  assert.equal(listening, peerPort);
  listenPorts.set(instanceId, peerPort);
  await peerFound(peer);
  const bPacket = packets.find((packet) => JSON.parse(packet.wire).instanceId === instanceId);
  assert.ok(bPacket, "B announcement");
  const b = JSON.parse(bPacket.wire);
  await until(async () => {
    const page = await readUi(cdp);
    return page.rows.some((row) => row.name === b.displayName) && page;
  }, "A shows B");
  const selected = await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.getAttribute("aria-pressed")`,
  );
  if (selected !== "true") {
    await cdp.evaluate(
      `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.click()`,
    );
    await twoFrames(cdp);
  }
  peer.send("NEXT");
  await cdp.evaluate(`document.querySelector(".radar-header .send-button")?.click()`);
  const pendingId = await peer.waitFor("PENDING", 22_000);
  peer.send("ACCEPT");
  await peer.waitFor("RECEIVING", 22_000);
  const outgoing = await until(async () => {
    const view = await readDeviceProgress(cdp, b.deviceId);
    return /^↑ (99|100)%$/u.test(view.pin ?? "") ? view : undefined;
  }, "outgoing progress");
  assert.match(outgoing.pin, /^↑ (99|100)%$/u);
  assert.equal(outgoing.row, outgoing.pin);

  await cdp.evaluate(`(() => {
    const original = window.dispatchEvent.bind(window);
    const held = [];
    let incomingId;
    let holding = false;
    let released = false;
    window.__progressHold = {
      incomingId: () => incomingId,
      release() {
        released = true;
        holding = false;
        for (const event of held.splice(0)) original(event);
      },
      restore() {
        window.dispatchEvent = original;
      },
    };
    window.dispatchEvent = (event) => {
      if (event.type === "transfers-changed") {
        const snapshot = event.detail;
        if (!incomingId) {
          const waiting = snapshot.records.find(
            (record) => record.direction === "receive" && record.state.kind === "waiting",
          );
          if (waiting) incomingId = waiting.transferId;
        }
        const current = incomingId && snapshot.records.find((record) => record.transferId === incomingId);
        if (!released && current?.state.kind === "completed") holding = true;
        if (holding) {
          held.push(new CustomEvent(event.type, { detail: event.detail }));
          return true;
        }
      } else if (holding && event.type === "transfer-progress") {
        held.push(new CustomEvent(event.type, { detail: event.detail }));
        return true;
      }
      return original(event);
    };
  })()`);

  const pausedAt = Date.now();
  try {
    peer.send("OFFER_FILES");
    await until(async () => {
      const dialog = await readReceiveDialog(cdp);
      const view = await readDeviceProgress(cdp, b.deviceId);
      return dialog.dialogCount === 1 && /^↑ (99|100)%$/u.test(view.row ?? "") ? view : undefined;
    }, "dialog with outgoing progress");
    const duringOffer = await readDeviceProgress(cdp, b.deviceId);
    assert.match(duringOffer.row, /^↑ (99|100)%$/u);
    await cdp.evaluate(`document.querySelector("dialog[open] .send-button")?.click()`);
    const incomingId = await until(async () => {
      const id = await cdp.evaluate("window.__progressHold?.incomingId?.()");
      return id || undefined;
    }, "incoming transfer id");
    await until(async () => {
      const view = await readDeviceProgress(cdp, b.deviceId);
      return /^⇅ (99|100)%$/u.test(view.pin ?? "") ? view : undefined;
    }, "duplex progress");
    const duplex = await readDeviceProgress(cdp, b.deviceId);
    assert.match(duplex.pin, /^⇅ (99|100)%$/u);
    assert.equal(duplex.row, duplex.pin);
    await cdp.evaluate("window.__progressHold.release()");
    const remaining = await until(async () => {
      const view = await readDeviceProgress(cdp, b.deviceId);
      return /^↑ (99|100)%$/u.test(view.row ?? "") ? view : undefined;
    }, "remaining outgoing");
    assert.match(remaining.row, /^↑ (99|100)%$/u);
    peer.send("DRAIN");
    assert.ok(Date.now() - pausedAt < 15_000, "duplex pause exceeded I/O timeout");
    const receivedId = await peer.waitFor("RECEIVED", 22_000);
    const results = JSON.parse(await peer.waitFor("FILE_RESULTS", 22_000));
    assert.deepEqual([receivedId, results[incomingId]], [pendingId, "completed"]);
    const final = await until(async () => {
      const view = await readDeviceProgress(cdp, b.deviceId);
      return view.row === "已送达" ? view : undefined;
    }, "send completed mark");
    assert.deepEqual([final.pin, final.row, final.badge], ["已送达", "已送达", "done"]);
    const expected = new Map([
      ["样本.bin", Buffer.from("old0")],
      ["样本 (1).bin", Buffer.from("old1")],
      ["样本 (2).bin", Buffer.from(Array.from({ length: 65539 }, (_, i) => i % 251))],
      ["_CON.txt", Buffer.alloc(0)],
      ["图_片___.txt", Buffer.from([0, 255, 1])],
    ]);
    assert.deepEqual((await readdir(downloads)).sort(), [...expected.keys()].sort());
    for (const [name, bytes] of expected)
      assert.deepEqual(await readFile(join(downloads, name)), bytes);
  } finally {
    await cdp.evaluate(`(() => {
      window.__progressHold?.release?.();
      window.__progressHold?.restore?.();
    })()`);
  }
  const transfer = (await readProbe(cdp)).transfer;
  assert.deepEqual(transfer.active, [1, 1]);
  assert.equal(transfer.reads.length, 1);
  assert.equal(transfer.nativeListens, 0);
}

async function main() {
  assert.equal(process.platform, "win32", "this acceptance test uses Windows and WebView2");
  const args = process.argv.slice(2);
  const desktopOnly = args[0] === "--pair" || args[0] === "--text";
  const peerExe = desktopOnly ? undefined : args.shift();
  const [mode, variant, ...extra] = args;
  assert.ok(
    (desktopOnly || peerExe) &&
      !extra.length &&
      (mode === "--acceptance"
        ? ["dev", "release", "debug-exe"].includes(variant)
        : mode === "--pair-load"
          ? variant === "release"
          : mode === "--text" ||
              mode === "--pair" ||
              mode === "--progress" ||
              mode === "--menu" ||
              mode === "--panel" ||
              (mode === "--cancel" && variant !== undefined)
            ? ["debug-exe", "release"].includes(variant)
            : variant === undefined &&
              [
                undefined,
                "--retry",
                "--recovery",
                "--transfer",
                "--send",
                "--receive",
                "--cancel",
                "--drop",
                "--resend",
                "--pair-flow",
              ].includes(mode)),
    "usage: node apps/desktop/tests/discovery-sync.mjs <Core test executable> [--transfer|--send|--receive|--drop|--resend|--retry|--recovery|--cancel [debug-exe|release]|--progress <debug-exe|release>|--text <debug-exe|release>|--pair <debug-exe|release>|--pair-flow|--pair-load release|--panel <debug-exe|release>|--menu <debug-exe|release>|--acceptance <dev|release|debug-exe>] (Core executable optional for --text and --pair)",
  );
  if (peerExe) await access(peerExe);
  if (variant !== "dev") await access(variant === "release" ? releaseExecutable : executable);

  if (mode === "--text") {
    // One file interrupts an open draft before the next text arrives.
    const prepare = async (label, dir) => {
      if (label !== "A") return [];
      const file = join(dir, "queue.txt");
      await writeFile(file, "queue");
      return [file];
    };
    await withTransferPair(variant, prepare, verifyTextPair);
    console.log(`text transfer passed (${variant})`);
  } else if (mode === "--pair") {
    await withTransferPair(variant, preparePairFiles, verifyFilePair);
    console.log(`T04 desktop pair passed (${variant})`);
  } else if (mode === "--pair-flow") {
    await runFlows({
      withTransferPair,
      readTransferSnapshot,
      respond,
      readSnapshot,
      readDeviceProgress,
      replaceNetworkState,
      until,
    });
    console.log("T11 desktop flows passed (debug-exe)");
  } else if (mode === "--pair-load") {
    await runLoad({
      withTransferPair,
      readTransferSnapshot,
      respond,
      readSnapshot,
      readDeviceProgress,
      replaceNetworkState,
      until,
      offer,
    });
    console.log("T11 desktop load passed (release)");
  } else if (mode === "--menu") {
    const tools = {
      installProbe,
      reload,
      readProbe,
      readSnapshot,
      readTransferSnapshot,
      twoFrames,
      until,
      peerFound,
      transferPortOf,
      startSend,
      startReceive,
      waitCancelEnd,
      waitDownloads,
    };
    for (const [scenario, pick] of [
      ["ui", "cancel"],
      ["delivery", "files"],
      ["duplex", "cancel-transfer"],
    ]) {
      await withDiscoveryFixture(peerExe, (fixture) => assertDeviceMenu(fixture, tools, scenario), {
        acceptance: variant,
        pick,
        receive: true,
      });
    }
    console.log(`T09 desktop menu passed (${variant})`);
  } else if (mode === "--acceptance") {
    await withDiscoveryFixture(peerExe, (fixture) => assertOfflineLifecycle(fixture, variant), {
      acceptance: variant,
    });
    console.log(`T07 Windows offline lifecycle passed (${variant})`);
  } else if (mode === "--retry") {
    for (const fault of ["network", "bind", "send"]) {
      await withDiscoveryFixture(peerExe, (fixture) => assertFaultRetry(fixture, fault), { fault });
    }
    console.log("T05 WebView2 discovery retry passed");
  } else if (mode === "--recovery") {
    await withDiscoveryFixture(peerExe, assertNetworkRecovery, { recovery: true });
    console.log("T06 WebView2 discovery recovery passed");
  } else if (mode === "--receive") {
    await withDiscoveryFixture(peerExe, assertReceive, { receive: true });
    console.log("T03 desktop receive passed");
  } else if (mode === "--drop") {
    await withDiscoveryFixture(peerExe, (fixture) =>
      assertFileDrag(fixture, { installProbe, reload, readProbe, readSnapshot, twoFrames, until }),
    );
    console.log("T06 desktop drop passed");
  } else if (mode === "--resend") {
    await withDiscoveryFixture(peerExe, (fixture) => assertResend(fixture, "accepted"), {
      pick: "files",
    });
    await withDiscoveryFixture(peerExe, (fixture) => assertResend(fixture, "deleted"), {
      pick: "files",
    });
    console.log("T08 desktop resend passed");
  } else if (mode === "--send") {
    await withDiscoveryFixture(peerExe, (fixture) => assertSend(fixture, "cancel"), {
      pick: "cancel",
    });
    await withDiscoveryFixture(peerExe, (fixture) => assertSend(fixture, "no-port"), {
      pick: "no-port",
    });
    await withDiscoveryFixture(peerExe, (fixture) => assertSend(fixture, "folder"), {
      pick: "folder",
    });
    await withDiscoveryFixture(peerExe, (fixture) => assertSend(fixture, "files"), {
      pick: "files",
    });
    console.log("T02 desktop send passed");
  } else if (mode === "--cancel") {
    const run = variant ?? "debug-exe";
    for (const scenario of [
      "withdraw",
      "peer-send",
      "peer-receive",
      "peer-exit",
      "desktop-exit",
      "send-wait",
      "send-live",
      "receive-live",
      "both",
    ]) {
      await withDiscoveryFixture(peerExe, (fixture) => assertCancel(fixture, scenario), {
        acceptance: run,
        pick: "cancel-transfer",
        receive: true,
      });
    }
    console.log(`T07 desktop cancel passed (${run})`);
  } else if (mode === "--panel") {
    const tools = {
      installProbe,
      reload,
      readProbe,
      readSnapshot,
      twoFrames,
      until,
      readTransferSnapshot,
      peerFound,
      transferPortOf,
      startSend,
      startReceive,
      waitCancelEnd,
      waitDownloads,
    };
    for (const [scenario, pick] of [
      ["ui", "cancel"],
      ["duplex", "cancel-transfer"],
      ["resend", "files"],
      ["receive", "cancel"],
    ]) {
      await withDiscoveryFixture(peerExe, (fixture) => assertPanel(fixture, tools, scenario), {
        acceptance: variant,
        pick,
        receive: true,
      });
    }
    console.log(`T10 desktop panel passed (${variant})`);
  } else if (mode === "--progress") {
    await withDiscoveryFixture(peerExe, assertProgressUi, { acceptance: variant });
    await withDiscoveryFixture(peerExe, assertProgressDuplex, {
      acceptance: variant,
      pick: "files",
      receive: true,
    });
    console.log(`T05 desktop progress passed (${variant})`);
  } else if (mode === "--transfer") {
    const occupier = createServer();
    for (;;) {
      try {
        occupier.listen(45679, loopback);
        await once(occupier, "listening", { signal: AbortSignal.timeout(3000) });
        break;
      } catch (error) {
        occupier.close();
        if (error?.code !== "EADDRINUSE") throw error;
        await sleep(500);
      }
    }
    try {
      await withDiscoveryFixture(peerExe, assertTransferStartup);
      console.log("T01 desktop transfer passed");
    } finally {
      occupier.close();
      await once(occupier, "close", { signal: AbortSignal.timeout(3000) });
    }
  } else {
    await withDiscoveryFixture(peerExe, assertDiscoverySync);
    await withDiscoveryFixture(peerExe, assertTitlebarFallback, { titlebar: "fail" });
    await withDiscoveryFixture(peerExe, assertSameIdentityFiltered, { sameIdentity: true });
    console.log("T04 WebView2 discovery sync passed");
  }
}

await main();
