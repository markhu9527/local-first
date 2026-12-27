import assert from "node:assert/strict";
import test from "node:test";
import { plan, verify } from "./ci.mjs";

const full = ["frontend", "core", "windows"];
function pull(files, { base = "dev", head = "feature/test", draft = false, source = 1 } = {}) {
  return plan({
    event: "pull_request",
    files,
    pr: { base: { ref: base, repo: { id: 1 } }, head: { ref: head, repo: { id: source } }, draft },
  });
}

test("docs, UI, core, desktop, individual platforms and mixed changes", () => {
  assert.deepEqual(pull(["README.zh.md", "docs/README.md"]), []);
  assert.deepEqual(pull(["apps/desktop/src/index.css", "pnpm-lock.yaml"]), ["frontend"]);
  assert.deepEqual(pull(["crates/core/src/lib.rs"]), ["core", "windows"]);
  assert.deepEqual(pull(["apps/desktop/src-tauri/src/transfer.rs"]), ["windows"]);
  assert.deepEqual(pull(["apps/desktop/src-tauri/src/windows_titlebar/layout.rs"]), ["windows"]);
  assert.deepEqual(pull(["apps/desktop/src/main.tsx", "Cargo.lock"]), full);
});

test("macOS changes keep Rust formatting without triggering Windows integration", () => {
  const assets = ["apps/desktop/src-tauri/Info.plist", "apps/desktop/src-tauri/icons/icon.icns"];
  const files = [...assets, "apps/desktop/src-tauri/src/discovery/network_monitor/macos.rs"];
  assert.deepEqual(pull(assets), []);
  assert.deepEqual(pull(files), ["core"]);
  assert.deepEqual(plan({ event: "push", files }), []);
  assert.deepEqual(pull([...files, "apps/desktop/src/main.tsx"]), ["frontend", "core"]);
});

test("CI and unknown files run every check, shared native code runs on Windows", () => {
  assert.deepEqual(pull([".github/workflows/ci.yml"]), full);
  assert.deepEqual(pull(["new-build-tool"]), full);
  assert.deepEqual(pull(["apps/desktop/src-tauri/src/transfer/clipboard.rs"]), ["windows"]);
});

test("drafts run lightweight checks, release and hotfix PRs run the full suite", () => {
  assert.deepEqual(pull(["Cargo.toml", "apps/desktop/package.json"], { draft: true }), [
    "frontend",
    "core",
  ]);
  for (const head of ["dev", "hotfix/restore"]) {
    assert.deepEqual(pull(["README.md"], { head, base: "main" }), [...full, "integration"]);
  }
  assert.throws(() => pull([], { base: "main" }), /Target dev/);
  assert.throws(() => pull([], { base: "main", head: "dev", source: 2 }), /Target dev/);
});

test("dev push, scheduled and manual runs", () => {
  assert.deepEqual(plan({ event: "push", files: ["docs/guide.md"] }), []);
  assert.deepEqual(plan({ event: "push", files: ["apps/desktop/src/main.tsx"] }), ["integration"]);
  assert.deepEqual(plan({ event: "schedule", alreadyChecked: true }), []);
  assert.deepEqual(plan({ event: "schedule", alreadyChecked: false }), full);
  assert.deepEqual(plan({ event: "workflow_dispatch" }), full);
});

test("CI Result rejects failures, cancellations and missing or unexpectedly skipped jobs", () => {
  const success = { result: "success" };
  const needs = {
    plan: { ...success, outputs: { jobs: '["windows"]' } },
    core: { result: "skipped" },
    windows: success,
  };
  verify(needs);
  for (const result of ["skipped", "failure", "cancelled"]) {
    assert.throws(() => verify({ ...needs, windows: { result } }), /windows/);
  }
  assert.throws(() => verify({ ...needs, windows: undefined }), /windows/);
  assert.throws(() => verify({ ...needs, plan: { result: "failure" } }), /planning/);
});
