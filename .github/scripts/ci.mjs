import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";

const all = ["frontend", "core", "windows", "macos"];

function affected(path) {
  if (/^(docs\/|README(?:\.[\w-]+)?\.md$|AGENTS\.md$|LICENSE$)/.test(path)) return [];
  if (
    ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "biome.json"].includes(path) ||
    /^apps\/desktop\/(src|tests|public)\//.test(path) ||
    /^apps\/desktop\/(package\.json|tsconfig\.json|components\.json|index\.html|vite\.config\.ts|postcss\.config\.js|tailwind\.config\.ts)$/.test(
      path,
    )
  ) {
    return ["frontend"];
  }
  const native = "apps/desktop/src-tauri/";
  if (path.startsWith(native) && !path.endsWith("Cargo.toml")) {
    const file = path.slice(native.length);
    if (["Info.plist", "icons/icon.icns", "src/discovery/network_monitor/macos.rs"].includes(file))
      return ["macos"];
    if (
      [
        "icons/icon.ico",
        "src/windows_titlebar.rs",
        "src/discovery/network_monitor/windows.rs",
      ].includes(file) ||
      file.startsWith("src/windows_titlebar/")
    )
      return ["windows"];
    return ["windows", "macos"];
  }
  if (path === "crates/core/src/transfer/load_tests/windows.rs") return ["windows"];
  if (path.startsWith("crates/core/") || /^Cargo\.(toml|lock)$/.test(path)) {
    return ["core", "windows", "macos"];
  }
  // New build inputs and changes to CI itself must not silently skip a platform.
  return all;
}

export function plan({ event, pr, files, alreadyChecked = false }) {
  if (event === "schedule") return alreadyChecked ? [] : all;
  if (event === "workflow_dispatch") return all;

  const selected = new Set(files.flatMap(affected));
  if (event === "push") {
    return selected.has("windows") || selected.has("frontend") ? ["integration"] : [];
  }
  if (event !== "pull_request") throw new Error("Unsupported CI event");
  if (pr.base.ref === "main") {
    if (pr.head.repo?.id !== pr.base.repo.id || !/^(dev|hotfix\/.+)$/.test(pr.head.ref)) {
      throw new Error("Target dev for regular changes. Only dev and hotfix/* can target main.");
    }
    if (!pr.draft) return [...all, "integration"];
  }
  if (pr.draft && (selected.has("windows") || selected.has("macos"))) {
    selected.add("core");
    selected.delete("windows");
    selected.delete("macos");
  }
  return all.filter((job) => selected.has(job));
}

export function verify(needs) {
  if (needs.plan.result !== "success") throw new Error("CI planning did not succeed");
  const jobs = JSON.parse(needs.plan.outputs.jobs);
  for (const job of jobs) {
    if (needs[job]?.result !== "success") throw new Error(job + " did not pass");
  }
  for (const [name, job] of Object.entries(needs)) {
    if (!["success", "skipped"].includes(job.result)) throw new Error(name + ": " + job.result);
  }
}

export function changes(event, payload) {
  let range;
  if (event === "pull_request") {
    const { base, head } = payload.pull_request;
    range = base.sha + "..." + head.sha;
  } else if (event === "push") {
    if (/^0+$/.test(payload.before)) return [".github"];
    range = payload.before + ".." + payload.after;
  } else {
    return [];
  }
  // Treat renames as deletion plus addition so both old and new paths count.
  const paths = execFileSync("git", ["diff", "--name-only", "--no-renames", "-z", range, "--"], {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  return paths.split("\0").filter(Boolean);
}

if (process.argv[2] === "plan") {
  const event = process.env.GITHUB_EVENT_NAME;
  const payload = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH, "utf8"));
  const jobs = plan({
    event,
    pr: payload.pull_request,
    files: changes(event, payload),
    alreadyChecked: Number(process.env.PREVIOUS_RUNS) > 0,
  });
  console.log("Selected jobs:", jobs);
  appendFileSync(process.env.GITHUB_OUTPUT, "jobs=" + JSON.stringify(jobs) + "\n");
} else if (process.argv[2] === "verify") {
  verify(JSON.parse(process.env.NEEDS));
}
