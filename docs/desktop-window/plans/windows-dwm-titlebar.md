# Windows 原生窗口按钮实施计划

Local First 保留单行标题栏，Windows 默认通过 DWM 绘制并处理最小化、最大化／还原、关闭三个按钮。Logo、应用名、「传输」和「设置」继续由 React 渲染。Windows 11 x64 单屏和双屏测试结果见[执行记录](#5-执行记录)。

## 1. 在实际主窗口验证 DWM

先做一个可单独撤回的原型，使用项目锁定的 Tauri 2.13.1、Tao 0.38.0 和 Wry 0.58.2。原型阶段用一个仅限 Windows 的内部开关控制窗口配置和安装入口。开启时临时隐藏 [WindowControls](../../../apps/desktop/src/window-controls.tsx)，关闭时保持现有行为。

- [x] 在 [main.rs](../../../apps/desktop/src-tauri/src/main.rs) 中仅对 Windows 的 `main` 窗口开启 `decorations`。保留系统菜单、缩放边框和按钮样式位。沿用 macOS 的独立配置，不全局修改 [tauri.conf.json](../../../apps/desktop/src-tauri/tauri.conf.json)。
- [x] 新增 [windows_titlebar.rs](../../../apps/desktop/src-tauri/src/windows_titlebar.rs)，仅在 `cfg(windows)` 下编译。复用 [windows-sys](../../../apps/desktop/src-tauri/Cargo.toml)，按需启用 `Win32_Graphics_Dwm`、`Win32_Graphics_Gdi`、`Win32_UI_Accessibility`、`Win32_UI_Controls`、`Win32_UI_HiDpi`、`Win32_UI_Shell` 和 `Win32_UI_WindowsAndMessaging`。
- [x] 在窗口线程用 [SetWindowSubclass](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-setwindowsubclass) 接入主窗口。按[微软的 DWM 自定义框架示例](https://learn.microsoft.com/en-us/windows/win32/dwm/customframe)调用 `DwmExtendFrameIntoClientArea` 扩展顶部框架，用 `WM_NCCALCSIZE` 调整客户区上沿，保留左右和底部系统边框。安装后用 `SWP_FRAMECHANGED` 触发重算。
- [x] 将 `WM_NCHITTEST` 等非客户区消息优先交给 [DwmDefWindowProc](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/nf-dwmapi-dwmdefwindowproc)，包括清除悬停高亮的 `WM_NCMOUSELEAVE`。系统已处理时返回其结果，其余消息沿 `DefSubclassProc` 传递。先确认原生按钮能绘制，再确认网页加载后仍可见、可点击。
- [x] 验证 WebView2 是否覆盖按钮。Wry 在主窗口内创建子窗口，并在 `WM_SIZE` 时让它铺满客户区。若发生遮挡，通过 `with_webview` 和 [Controller.ParentWindow](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2controller#get_parentwindow) 取得并核实 Wry 容器句柄。只对该子窗口试用 [SetWindowRgn](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowrgn) 扣除按钮区域，检查露出的宿主背景及鼠标路由。保持 WebView 原点不变，避免文件拖放坐标偏移。无需裁剪即可通过时省去这一步。

**继续条件**　在系统启用[贴靠布局](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/ui/apply-snap-layout-menu)时，普通和最大化窗口均只显示一组系统按钮。鼠标悬停最大化／还原按钮能打开布局菜单并完成贴靠，三个按钮点击有效，移出后高亮消失。「传输」和「设置」仍可点击。用整窗截图和实际鼠标操作记录结果，单独记录命中返回值。若有命中但无可见按钮，或 WebView2 挡住输入，保留当前实现并记录失败条件，不把原型设为默认。

## 2. 接入窗口生命周期和失败恢复

- [x] 将窗口安装和现有 `discovery::setup` 放入同一个 Tauri `setup`，保留文件拖放和 `discovery::on_run_event`。窗口适配失败不阻止设备发现和传输启动。关闭按钮与 Alt+F4 都走 Tauri 原有退出流程。
- [x] 核对普通窗口顶部和两角的缩放命中。若 WebView2 拦截上边缘，按当前 DPI 在容器上沿留出缩放区域，在 DWM 未命中按钮时判定顶边和两角。最大化时去掉这块区域，确保右上角可直接点击关闭。
- [x] 兼容 `WM_NCCALCSIZE` 的两种参数形式。核对 Tao 计入标准标题栏后的初始尺寸和 `WM_GETMINMAXINFO`，按实测差值修正，保持网页初始尺寸 800 × 540、最小尺寸 320 × 400。最大化时以所在屏幕工作区为准，核对还原位置。任务栏自动隐藏另列为待验收项。
- [x] 窗口可见后读取 [DWMWA_CAPTION_BUTTON_BOUNDS](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/ne-dwmapi-dwmwindowattribute)，把相对外窗的矩形转换到 WebView 坐标。右侧留白取 WebView 右缘到按钮区左缘的距离。窗口隐藏或最小化时矩形可能无效，保留上次有效值，首次显示和还原后重新测量。不能以隐藏状态下的测量成功作为显示窗口的前提。
- [x] 在 Wry 更新容器尺寸后重算裁剪。跨屏时让 Tao 处理 [WM_DPICHANGED](https://learn.microsoft.com/en-us/windows/win32/hidpi/wm-dpichanged)，再按新 DPI 复测。收到 `WM_DWMCOMPOSITIONCHANGED` 时[重新扩展框架](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/nf-dwmapi-dwmextendframeintoclientarea)。缓存相同几何结果，避免设置区域触发的消息递归。
- [x] 若安装失败、可见后持续取不到有效边界或裁剪失败，撤销本模块的裁剪、框架扩展和子类回调，通过 Tauri 恢复 `decorations: false`，再通知前端显示原有按钮。记录失败阶段和系统错误，本窗口本次运行不反复切换。正常销毁时在 `WM_NCDESTROY` 解除子类并释放状态。裁剪区域设置成功后由系统持有，失败时自行释放。

## 3. 接入 React 布局和主题

- [x] 在 [vite.config.ts](../../../apps/desktop/vite.config.ts) 区分 Windows 构建目标和本地开发环境的 `windows`、`win32`。在 [main.tsx](../../../apps/desktop/src/main.tsx) 用 `isTauri()` 限制桌面调用，将现有原生按钮布尔值拆成明确的布局模式。

| 运行环境 | 左侧 | 右侧 |
| --- | --- | --- |
| Windows DWM | 原有 Logo 和应用名 | 按实测宽度留白，不挂载 `WindowControls` |
| macOS | 保留红黄绿按钮的 88 px 留白 | 保留传输、设置 |
| Windows 回退及其他桌面平台 | 保持现状 | 复用 `WindowControls` 和现有权限 |
| 浏览器预览 | 保持现状 | 无窗口控制按钮，不调用桌面接口 |

- [x] Windows 页面先监听布局变化，再通过一个 Tauri 命令读取当前模式、右侧留白和修订号。复用 [page_events.rs](../../../apps/desktop/src-tauri/src/page_events.rs) 只推送变化后的快照，忽略晚到的旧值。启动和刷新期间先预留按钮空间，避免出现两组按钮。开关关闭或安装失败时返回自绘模式。原生模式下不查询 `isMaximized()`，鼠标移动和命中测试不产生 IPC，连续调整大小且留白不变时不推送事件。
- [x] 在 [index.css](../../../apps/desktop/src/index.css) 保留 40 px 标题栏。按当前缩放将物理留白换算成 CSS 像素并向上取整，写入右内边距，不写死三个按钮的宽度。窄窗口优先收起应用名，保证 Logo、进度角标、设置和拖动区域可用。检查[传输面板](../../../apps/desktop/src/transfer-panel.css)在 600 px 断点两侧的定位，防止面板与系统按钮重叠。
- [x] 沿用 [WebView2 拖动区域](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2settings9)和 Tauri 的拖动标记。空白与 Logo 可拖动、双击切换最大化、右键打开系统菜单。「传输」、面板和「设置」保持可点击。仅在初始化及应用主题改变时从 Rust 端调用 `WebviewWindow::set_theme` 同步主题，检查按钮背景与网页衔接，保留系统高对比度行为。

## 4. 验收与切换默认实现

| 检查 | 通过标准 |
| --- | --- |
| Rust 单元测试 | 覆盖窗口到容器坐标转换、负屏幕坐标、分数缩放取整、矩形无效及恢复、重复事件去重和失败清理 |
| [discovery-sync.mjs](../../../apps/desktop/tests/discovery-sync.mjs) | 修改 `assertTitlebar` 和 `assertDeviceControls` 的中英文断言。原生模式只检查网页中的传输和设置，双击 Logo 两次并核实真实最大化和还原状态。单独模拟安装失败，验证原有三个网页按钮仍可用 |
| [transfer-panel.mjs](../../../apps/desktop/tests/transfer-panel.mjs) | `assertPanelLayout` 改为比较设置按钮右缘与系统保留区左缘，回退模式继续检查 `.window-close`。复验 800、540、320 px 宽度下的两套主题和面板操作 |
| 原生窗口 | 用测试进程的 HWND 核对三个按钮分别命中 `HTMINBUTTON`、`HTMAXBUTTON`、`HTCLOSE`。实测悬停贴靠、按下后移出取消、失焦、最小化后从任务栏恢复、Alt+Space、Win+方向键、关闭及 Alt+F4。网页截图和模拟点击不能代替此项 |
| 布局和兼容性 | 实测 100%、125%、150%、200% 缩放，跨不同 DPI 屏幕、贴靠、边角缩放、最大化和还原。检查无双标题栏、按钮遮挡、白边或窗口尺寸漂移。复验收件弹窗、文件拖放、传输中关闭后的资源释放 |

**执行顺序**　在仓库根目录按 [Windows 开发说明](../../../README.md#windows-开发)执行以下检查。用 `cargo test --locked -p local-first-core --lib --no-run` 输出的测试程序路径作为[桌面验收脚本](../../../apps/desktop/tests/discovery-sync.mjs)的第一个参数。下表中的验收参数分次执行。

| 阶段 | 命令与验收参数 |
| --- | --- |
| 基础检查 | `pnpm build`、`pnpm format:check`、`pnpm lint`、`cargo fmt --all --check`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked` |
| 开发与 Debug | `pnpm tauri dev` 完成实机检查后退出。用 `pnpm dev` 单独提供 Vite，在另一终端执行 `node apps/desktop/tests/discovery-sync.mjs <Core 测试程序路径>`，先不带额外参数，再分别加 `--panel debug-exe`、`--drop`、`--receive`、`--cancel debug-exe` |
| Release | 停止 Vite，运行 `pnpm tauri build --no-bundle`，独立启动 `target/release/local-first.exe` 复验原生窗口。退出后分别跑 `--acceptance release`、`--panel release`、`--cancel release` |

根据确认后的范围，Windows 11 单屏 100% 缩放验收通过后默认启用 DWM，其余兼容性检查继续跟踪。记录 Windows 和 WebView2 版本、缩放、命中结果、截图及未覆盖的环境。Windows 10 和 macOS 未实测时单独标注。若发现回归，切换到自绘模式后重启复验。

## 5. 执行记录

2026-12-24 在 Windows 11 专业版 26H2 x64（26300.10251）、WebView2 159.0.4402.78 上验证。单屏 1920 × 1080，工作区 1920 × 1032，缩放 100%（96 DPI），任务栏常显，已启用贴靠布局。

**默认模式**　Windows 默认启用 DWM。桌面验收脚本不再为常规启动指定标题栏模式，直接检查应用的默认行为。按 [Windows 开发说明](../../../README.md#安装与启动)设置 `LOCAL_FIRST_WINDOWS_TITLEBAR=custom` 可复验自绘分支。无参数验收还会单独用 Debug 的 `fail` 模式在首次裁剪成功后模拟安装失败，检查网页按钮和窗口实际状态。

### 实机结果

用测试进程的主窗口句柄发送 `WM_NCHITTEST`，并在系统桌面用鼠标和键盘输入验证。三处命中均由主窗口接收。下表的尺寸和留白为物理像素。

| 状态 | WebView 尺寸 | 右侧留白 | 顶部屏外高度 | 最小化 | 最大化或还原 | 关闭 |
| --- | --- | --- | --- | --- | --- | --- |
| [普通](images/dwm-normal.png) | 800 × 540 | 145 | 0 | 8 | 9 | 20 |
| [最大化及悬停菜单](images/dwm-snap-menu.png) | 1920 × 1040 | 147 | 8 | 8 | 9 | 20 |
| [左侧贴靠](images/dwm-snapped.png) | 958 × 1031 | 145 | 0 | 8 | 9 | 20 |

返回值 8、9、20 分别对应 `HTMINBUTTON`、`HTMAXBUTTON`、`HTCLOSE`。普通窗口和最大化窗口均可从悬停菜单选择区域贴靠。实测移出清除高亮、按下后移出取消、失焦、最小化后从任务栏恢复、双击 Logo 最大化和还原、拖动、右键系统菜单、Alt+Space、Win+右方向键、点击关闭及 Alt+F4。最大化后点击屏幕右上角可关闭窗口。顶边和左右上角均可拖动缩放，最小客户区为 320 × 400。

### 关键处理

- 未裁剪时，主窗口命中值正确，但 WebView2 挡住绘制和输入。仅对 `Controller.ParentWindow` 返回的直属 Wry 子窗口设置区域，扣除按钮和普通窗口顶部缩放条。用 GDI 黑色画刷将露出区域的 alpha 清零后，DWM 才能显示按钮。深色主题同步设置系统标题栏底色，避免按钮区出现黑块。
- 100% 缩放时，Tao 计入的标准标题栏和上边框共 31 px。移除后按实际差值修正初始高度，最小高度按当前 DPI 的系统边框修正。最大化时若在 `WM_NCCALCSIZE` 中将上沿下移到工作区，按钮可见却返回 `HTCLIENT`。保留外窗上沿后，由页面根据工作区补偿屏外部分，保持 WebView 原点和拖放坐标不变。
- [布局换算](../../../apps/desktop/src-tauri/src/windows_titlebar/layout.rs)向上取整。右侧留白、顶部偏移和模式均未变化时不推送事件。恢复显示时重新读取边界，连续无效时每隔 100 ms 重试，五次后[回退到自绘按钮](images/dwm-fallback.png)。
- [收件弹窗](images/dwm-receive.png)的遮罩避开原生标题栏。用两个独立的 Release 实例、回环网络和临时目录验证文件传输。通过 Windows 原生拖放分别将文件拖到贴靠窗口的侧栏和最大化窗口的扫描图上，接收后逐字节核对内容一致。

### 双屏与不同缩放

左屏为 1920 × 1080，100% 缩放，横坐标从 −1920 开始。右侧主屏为 3840 × 2160，分别验证 125%、150% 和 200% 缩放。测试使用独立 Release 窗口，以系统鼠标输入拖过屏幕边界，松开后再从标题栏不同位置起拖。

从左屏拖回 150% 主屏时，外窗已从 815 px 变宽到 1223 px，DWM 返回的按钮右缘仍在旧窗口的 805 px 处。按这组坐标裁剪会让[右侧留白达到 418 CSS px](images/dwm-cross-screen-before.png)，导致部分空白区域拖不动。直接设置窗口位置没有复现这个问题。

[布局测量](../../../apps/desktop/src-tauri/src/windows_titlebar/layout.rs)现在检查按钮右缘与外窗右边的距离。若空隙超过左右边框总宽，暂时保留上次裁剪，复用已有的重试逻辑。实测按钮右缘随后更新到 1213 px，[右侧留白恢复至 146 CSS px](images/dwm-cross-screen-after.png)。

| 主屏缩放 | 返回主屏后的留白（普通／最大化，CSS px） | 标题栏再次起拖 | 连续往返 5 次后主屏客户区变化 |
| --- | --- | --- | --- |
| 125% | 148／149 | 15/15 | 无变化 |
| 150% | 146／148 | 15/15 | 宽度增加 1 个物理像素 |
| 200% | 146／147 | 15/15 | 高度增加 1 个物理像素 |

每组测试点为相对标题栏左上角的横坐标 23、155、305、435、548 和纵坐标 10、21、34 的组合，单位为 CSS px。首次往返产生的尺寸差没有继续累积。两屏普通和最大化窗口的三个原生按钮命中均为 8、9、20。「传输」「设置」及明暗主题切换正常。

在 100% 和 150% 两屏分别从最大化窗口起拖，跨屏后均可还原、再次拖动。拖动左上角缩至最小时，两屏的网页尺寸均为 320 × 400 CSS px，设置和原生按钮仍可用。

### 验收范围

- [x] 第 4 节的前端构建、格式、静态检查和 Rust 工作区测试通过。Rust 测试通过 236 项，按仓库配置忽略 5 项，覆盖负坐标、分数缩放、跨屏时的过期按钮位置、无效边界恢复、快照去重及 GDI 区域释放。
- [x] 开发窗口和独立 Release 启动通过。Debug 无参数、传输面板、拖放、收件与取消验收通过。Debug 自绘模式另跑无参数和面板验收。Edge 浏览器预览无窗口按钮。
- [x] Release 的 `--acceptance release`、`--panel release`、`--cancel release` 均通过，覆盖离线生命周期、传输面板、取消传输和传输中退出后的资源释放。明暗主题均检查 800、601、600、540、320 px 宽度。
- [x] 切换默认模式后，分别在未设置标题栏环境变量和指定 `custom` 时复跑 Release 离线验收。两次均通过，确认默认使用 DWM、手动切回自绘以及双击 Logo 最大化和还原。
- [x] 完成 100% 与 125%、150%、200% 的双向跨屏拖动验收。开启[系统高对比度](images/dwm-high-contrast.png)后，WebView2 报告强制配色生效。100% 和 150% 双屏上均可拖动、最大化和还原，关闭高对比度后恢复原主题。
- [x] 开启自动隐藏任务栏后，两屏工作区分别扩展到 1920 × 1080 和 3840 × 2160。最大化、还原、跨屏拖动和按钮命中通过。主屏任务栏隐藏时，鼠标触底可唤出。
- [ ] 两屏任务栏未能稳定自动收起，副屏触底唤出未能验证。光标离开底边 10 秒后，两屏任务栏仍可见。应用启动前和普通 Win32 对照窗口最大化时也观察到任务栏常显。测试后已恢复原缩放、主题和任务栏设置。
- [ ] Windows 10 和 macOS 不在本次验收范围。
