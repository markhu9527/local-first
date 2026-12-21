# Local First

[中文](./README.md)

Local First is a peer-to-peer file and text transfer tool for local networks. Devices can transfer directly without internet access, accounts, or a central server. Devices do not pair, and the app keeps no trusted-device list; the receiver confirms each transfer request.

To switch to English, click the gear in the upper-right corner and select **English** under **语言** (Language). The app starts in Simplified Chinese and remembers your choice on this device.

The desktop app currently provides LAN device discovery. After launch it listens on a transfer port and includes that port in discovery announcements. After selecting a device, click the paper-plane button in the top-right of the radar plot to multi-select files and send them immediately, or drag files onto a device on the radar plot or in the sidebar and drop to send. Right-click a device on the radar plot or in the sidebar, or focus the device and press Shift+F10 or the Menu key, to open a menu that can send files to that device, cancel in-progress transfers, or resend. If a send did not succeed, you can resend to that device from the sidebar. Incoming file requests are confirmed one by one in arrival order; you can accept all files or only some of them, and the selected files are saved to Downloads. The radar plot and sidebar show transfer direction, aggregate progress, and completion marks for each device. The sidebar can cancel every in-progress transfer with one device at once; for 5 seconds after a receive completes, you can show the first received file in its folder. Click the two-way arrow or progress ring in the title bar to open the Transfers panel. The panel lists every transfer from this run and supports canceling, resending, locating files, or removing finished records one by one. The Rust Core provides mutual TLS authentication, mixed text and file transfer, partial receive, progress reporting, and cancel. The following topic guides are in Chinese. [LAN device discovery](./docs/device-discovery/README.md) · [LAN data transfer](./docs/data-transfer/README.md)

[Documentation](./docs/README.md) · [Initial scope and version roadmap](./docs/init_design.md)

## Windows development

The local verification environment is Windows 11 x64, Node.js 22.22.2, pnpm 10.33.0, Rust and Cargo 1.100.1 (`stable-x86_64-pc-windows-msvc`), Visual Studio Community 2022 17.8.7 with the Desktop development with C++ workload, Windows SDK 10.0.22621.0, and WebView2 159.0.4402.55.

For first-time setup, see [Tauri Windows prerequisites](https://v2.tauri.app/start/prerequisites/#windows). After installing Rust with [rustup](https://rust-lang.org/tools/install/), reopen the terminal. Run the commands below from the repository root.

### Install and start

```powershell
pnpm install --frozen-lockfile
cargo fetch --locked --target x86_64-pc-windows-msvc
pnpm tauri dev
```

`pnpm tauri dev` starts Vite and opens the desktop window. To debug the frontend alone, run `pnpm dev` and open `http://127.0.0.1:1420`. Both modes share the same port.

To try [LAN device discovery](./docs/device-discovery/README.md), open the desktop app on two devices on the same LAN. Running the frontend alone does not start the discovery service.

### Build and check

```powershell
pnpm build
pnpm format:check
pnpm lint
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
```

`pnpm build` runs the TypeScript type check first, then writes the frontend output to `apps/desktop/dist/`. Use `pnpm format` and `cargo fmt --all` to format frontend and Rust code.

### Release build

Close the development process, then build and run the Windows executable directly.

```powershell
pnpm tauri build --no-bundle
.\target\release\local-first.exe
```
