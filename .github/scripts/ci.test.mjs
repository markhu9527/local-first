import assert from "node:assert/strict";
import test from "node:test";
import { plan, verify } from "./ci.mjs";

const full = ["frontend", "core", "windows", "macos"];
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
  assert.deepEqual(pull(["crates/core/src/lib.rs"]), ["core", "windows", "macos"]);
  assert.deepEqual(pull(["apps/desktop/src-tauri/src/transfer.rs"]), ["windows", "macos"]);
  assert.deepEqual(pull(["apps/desktop/src-tauri/src/windows_titlebar/layout.rs"]), ["windows"]);
  assert.deepEqual(pull(["apps/desktop/src-tauri/src/discovery/network_monitor/macos.rs"]), [
    "macos",
  ]);
  assert.deepEqual(pull(["apps/desktop/src/main.tsx", "Cargo.lock"]), full);
});

test("CI, unknown files and shared native code retain ARM64 coverage", () => {
  assert.deepEqual(pull([".github/workflows/ci.yml"]), full);
  assert.deepEqual(pull(["new-build-tool"]), full);
  assert.deepEqual(pull(["apps/desktop/src-tauri/src/transfer/clipboard.rs"]), [
    "windows",
    "macos",
  ]);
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
    plan: { ...success, outputs: { jobs: '["macos"]' } },
    windows: { result: "skipped" },
    macos: success,
  };
  verify(needs);
  for (const result of ["skipped", "failure", "cancelled"]) {
    assert.throws(() => verify({ ...needs, macos: { result } }), /macos/);
  }
  assert.throws(() => verify({ ...needs, macos: undefined }), /macos/);
  assert.throws(() => verify({ ...needs, plan: { result: "failure" } }), /planning/);
});
