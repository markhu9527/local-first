<h1 align="center">
  <img src="./apps/desktop/src/assets/logo.svg" width="72" alt=""><br>
  Local First
</h1>

<p align="center">
  <strong>Share files and text over your local network.</strong><br>
  No internet. No accounts. No pairing.
</p>

<p align="center">
  <a href="./README.zh.md">简体中文</a> · English<br>
  <a href="#quick-start">Quick start</a> · <a href="./docs/README.md">Documentation</a> · <a href="#windows-development">Windows development</a> · <a href="./docs/init_design.md#后续版本规划">Roadmap</a>
</p>

Local First is an open-source desktop app for sending files and plain text between nearby computers. The recipient confirms each request before any content travels over the encrypted connection. No cloud relay is involved.

![The Local First desktop radar and device list showing one outgoing and one incoming transfer](./docs/data-transfer/images/desktop-en.png)

*The devices and transfer progress shown here are sample data. See [tested configurations](./docs/data-transfer/README.md#验证范围) for platform coverage.*

## Features

- **Automatic discovery** — Find devices on the same subnet without entering IP addresses.
- **Encrypted transfers** — Devices connect directly over TLS 1.3, even without internet access.
- **Selective receiving** — Send multiple files at once. The recipient reviews each request and only the selected files are transferred.
- **Plain text** — Edit a message or send your clipboard text directly. The recipient can view it or copy it to their clipboard. Local First never monitors or syncs the clipboard.
- **Transfer controls** — Track progress by device on the radar. Open the Transfers panel to cancel a transfer, resend files, or locate received files.

## Quick start

1. Open Local First on two computers on the same local network. For setup, see [Install and start on Windows](#install-and-start) or [Build and install on macOS](#build-and-install-on-macos).
2. To send files, drag them onto a device on the radar or in the sidebar. The recipient chooses which files to save to Downloads.
3. To send text, select a device. Click **T** to review and edit the clipboard text, or click the clipboard icon to send it immediately. The recipient chooses **Accept and view**, **Accept and copy**, or **Decline**.

Each message can contain up to 1 MiB of UTF-8 text. Check the text before sending if it might include a file path. Closing the viewer discards the text. Transfer records cannot reopen or resend it. Your system clipboard and its history are separate.

To switch from Simplified Chinese to English, click the gear icon and select **English** under **语言** (Language).

If the other computer doesn’t appear, check that both computers are on the same IPv4 subnet and that the network allows UDP multicast. See [device discovery](./docs/device-discovery/README.md).

## Architecture

The desktop app uses React and Tauri. A standalone Rust library handles device discovery, mutual TLS authentication, and file and text transfers. File contents stay in Rust and never pass through the frontend.

The following guides are in Chinese.

[Device discovery](./docs/device-discovery/README.md) · [Data transfers](./docs/data-transfer/README.md) · [Plain text and clipboard](./docs/data-transfer/text-transfer.md) · [Transfer protocol](./docs/data-transfer/protocol.md) · [Desktop window and title bar](./docs/desktop-window/README.md)

## Windows development

The local verification environment is Windows 11 x64, Node.js 22.22.2, pnpm 10.33.0, Rust and Cargo 1.100.1 (`stable-x86_64-pc-windows-msvc`), Visual Studio Community 2022 17.8.7 with the Desktop development with C++ workload, Windows SDK 10.0.22621.0, and WebView2 159.0.4402.78.

For first-time setup, see [Tauri Windows prerequisites](https://v2.tauri.app/start/prerequisites/#windows). After installing Rust with [rustup](https://rust-lang.org/tools/install/), reopen the terminal. Run the commands below from the repository root.

### Install and start

```powershell
pnpm install --frozen-lockfile
cargo fetch --locked --target x86_64-pc-windows-msvc
pnpm tauri dev
```

`pnpm tauri dev` starts Vite and opens the desktop window. To debug the frontend alone, run `pnpm dev` and open `http://127.0.0.1:1420`. Both modes share the same port.

Windows uses native caption buttons by default. On Windows 11, hover over Maximize or Restore to open Snap Layouts. The app falls back to its own controls if native setup fails. To use the app’s controls manually, run `$env:LOCAL_FIRST_WINDOWS_TITLEBAR = "custom"` in PowerShell before starting the desktop app. Run `Remove-Item Env:LOCAL_FIRST_WINDOWS_TITLEBAR` and restart the app to restore the default.

To try [LAN device discovery](./docs/device-discovery/README.md), open the desktop app on two devices on the same LAN. Running the frontend alone does not start the discovery service.

### Build and check

```powershell
pnpm build
pnpm format:check
pnpm lint
node --test "apps/desktop/tests/*.test.mjs"
node --test .github/scripts/ci.test.mjs
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
```

`pnpm build` runs the TypeScript type check first, then writes the frontend output to `apps/desktop/dist/`. Use `pnpm format` and `cargo fmt --all` to format frontend and Rust code.

### Branches and continuous integration

- Start `feature/*` and `fix/*` branches from `dev`, the default branch. Open pull requests back to `dev`.
- Release from `dev` into `main`. Start urgent `hotfix/*` branches from `main` and target `main`. Use merge commits to preserve history and sync `main` back to `dev` through a pull request after releases and hotfixes.
- Short-lived branches can be deleted after merge. Both long-lived branches require **CI Result**. Complete manual acceptance before merging.

[CI](.github/workflows/ci.yml) selects jobs by [changed path](.github/scripts/ci.mjs). Drafts run lightweight checks. On ready PRs to `dev`, documentation-only changes check the selection rules, frontend changes run frontend checks, and shared Rust changes run on Windows x64. Core changes also run on Linux. Workflow changes and unrecognized paths trigger all three checks. Run [macOS ARM64 checks locally](#build-and-install-on-macos). They do not affect **CI Result**.

Windows-related pushes to `dev` run [two-instance integration tests](.github/workflows/integration.yml). The nightly run checks all three jobs at 18:17 UTC and skips commits already checked by the schedule. Release and hotfix PRs require all three checks and integration tests. Both workflows can also run manually from **Actions**.

Push a `vX.Y.Z` tag matching the workspace version on a release commit in `main` to [build and publish](.github/workflows/release.yml) the Windows x64 installer, Apple silicon DMG and SHA-256 checksums on GitHub Releases. Manual runs only build artifacts. Both installers are unsigned and the DMG is unnotarized.

### Release build

Close the development process, then build and run the Windows executable directly.

```powershell
pnpm tauri build --no-bundle
.\target\release\local-first.exe
```

## Build and install on macOS

On a Mac with Apple silicon, install the Xcode Command Line Tools, Node.js, pnpm, and a native ARM64 Rust toolchain. From the repository root, run the Rust formatting check, Clippy, workspace tests, and desktop build.

```sh
rustup component add clippy rustfmt
pnpm install --frozen-lockfile
pnpm check:macos
```

To build the Apple silicon DMG, run `pnpm build:dmg`. Open the DMG in `target/aarch64-apple-darwin/release/bundle/dmg/` and drag **Local First** into Applications. On first launch, allow local network access so the app can discover nearby devices.

The packaging command skips certificate signing and Apple notarization. macOS may block the app if you download it from the internet. Only if you trust the source, choose **Open Anyway** in **System Settings → Privacy & Security**.

## License

[MIT](./LICENSE)
