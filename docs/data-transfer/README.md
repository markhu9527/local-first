# 局域网数据传输

在同一局域网的两台设备上打开 Local First，即可向[在线设备](../device-discovery/README.md#功能与操作)发送一批文件或一段纯文本。无需配对。接收方逐笔确认后，发送方才传输获准的内容。Rust Core 的[协议](protocol.md)允许混合清单，桌面端只接受纯文件清单或单段文本。

## 收发流程

文件和文本共用收件队列。确认框按到达顺序显示来源、排队笔数和剩余时间。**每笔请求从到达起倒计时 60 秒，排队期间也会超时。** 窗口不在前台时，应用请求任务栏提醒。

### 收发纯文本

选中设备后，在扫描图右上角或设备菜单选择发送方式。

- **发送文本**　点 **T** 打开编辑框，应用读取一次剪贴板纯文本。可以修改、粘贴或自行输入。Windows 按 `Ctrl+Enter` 发送，macOS 按 `⌘+Enter` 发送。取消编辑不创建记录。
- **发送剪贴板文本**　点剪贴板图标立即发起请求，不再弹出编辑框。此后修改剪贴板不会改变已提交的内容。应用只读取系统提供的纯文本，包括明确提供的路径文本，不提取 HTML 或转换文件列表。没有可用纯文本、读取失败或文本超长时停止直发，编辑框仍可手动输入。

每笔限 **1 至 1,048,576 个 UTF-8 字节**。保留空白、缩进和末尾换行，按实际提交的字符串计数。剪贴板或编辑框可能转换换行符。应用不监听或自动同步剪贴板。

确认前，接收方只看到来源、类型、大小和排队信息。可以拒绝，或选择以下任一操作。

| 操作 | 收到完整正文后 |
| --- | --- |
| 接收并复制 | 写入一次系统剪贴板。写入失败自动打开查看框，可重试复制或手动选择文字 |
| 接收并查看 | 在只读查看框中选择文字或点「复制全文」。单纯查看不会改动剪贴板，也不会打开链接 |

编辑时有请求到达，先处理收件，队列清空后恢复草稿和选区。查看时新请求排队，关闭查看框后才会显示仍有效的下一笔。关闭或刷新后不能从记录找回正文。应用不会清空系统剪贴板或其历史。

「已送达」表示对端已发回传输回执，即使对方复制失败也仍然成立。只支持文件的旧桌面端会拒收文本，发送端显示「对方已拒绝」，不会改发文件。

### 发送文件

发送方先发清单，收到确认后才读取选中的文件。下例中，接收方选了第一个和第三个文件，下载目录中已有 `报告.pdf`。

```mermaid
sequenceDiagram
    participant S as 发送端
    participant R as 接收端
    participant D as 下载目录
    S->>R: 清单（报告.pdf、草稿.txt、数据.csv）
    Note over R: 取消勾选草稿，点击「接收 2 个」
    R-->>S: 接收报告和数据
    S->>R: 传输报告.pdf 和数据.csv
    R->>D: 保存为报告 (1).pdf
    R-->>S: 报告已保存
    R->>D: 保存数据.csv
    R-->>S: 数据已保存
    Note over S: 显示「已送达 2/3 个文件」
```

- **选文件**　选中设备，点击扫描图右上角的纸飞机。也可右键设备，选择「发送文件…」。用键盘时，聚焦设备后按 `Shift+F10` 或菜单键。系统对话框支持多选，取消选择不创建记录。
- **拖放**　将文件拖到扫描图或侧栏中的在线设备上，核对高亮的设备名，松开即发送。折叠侧栏也能接收拖放。含文件夹、未命中设备，或指针未动而原目标已离线时，均不发送。
- **Windows 权限**　以管理员身份运行时，系统可能拦截来自普通资源管理器的拖放，此时可用纸飞机按钮。

### 确认与保存

```mermaid
flowchart TB
    Choice{"处理队首请求"} -->|拒绝或超时| Skip["结束请求"]
    Choice -->|全部或部分接收| Prepare["创建 .lfpart 临时文件"]
    Prepare -->|失败且未过期| Choice
    Prepare -->|成功| Accept["发回确认，逐个接收文件"]
    Accept -->|单个文件写足并关闭| Save["改名保存，重名时加编号"]
    Accept -->|取消、断线或写入失败| Clean["只清理未完成的临时文件"]
```

单个文件可直接接收或拒绝。多个文件默认全选，勾选时同步显示数量和大小，空选时禁用接收按钮。同一笔请求更新时保留勾选，下一笔恢复全选。超时或发送方撤回后，确认框切到下一笔。

默认保存到系统「下载」目录。应用按 Windows 规则处理文件名，保留已有文件，不添加网络来源标记。传输中断时已保存的文件仍可用。进程崩溃可能留下 `.lfpart` 文件。

### 管理传输

点击标题栏的双向箭头或进度环打开「传输」面板。记录保留到本次运行结束。设备从在线列表消失后，面板仍显示原设备名，可继续查看进度或取消。文本记录以「纯文本」显示，所有终态均不能重发或定位。

| 操作 | 设备菜单或侧栏 | 传输面板 |
| --- | --- | --- |
| 取消 | 对该设备全部可取消记录执行「取消发送」「取消接收」或「取消收发」 | 取消一笔 |
| 重新发送 | 按登记顺序重发该设备所有符合条件的文件记录，单笔失败不影响后续 | 重发一批文件 |
| 在文件夹中显示 | 文件接收完成标记显示的 5 秒内可从侧栏打开 | 已完成的文件接收记录保留期间均可打开 |
| 移除记录 | 无 | 逐笔移除，或点扫帚清除全部已结束记录。已保存文件不受影响 |

**取消**　连接中、等待对方确认和发送中都能取消发送。待确认的请求可在确认框拒绝，开始接收后才能取消接收。结果以 Core 事件为准，界面区分「已取消」「对方已取消」和「对方已退出」。

**重发**　文件发送失败、取消、超时，或对方拒绝、退出、正忙时均可重发。已送达或被对方判为无效（`rejected(invalid)`）的记录不可重发。重发会从原路径读取整批文件的当前内容，发给同一设备。

**定位**　「在文件夹中显示」会选中接收清单里最靠前的已选文件。上例会定位到 `报告 (1).pdf`。

## 状态与进度

| 方向 | 正常状态顺序 | 何时完成 |
| --- | --- | --- |
| 发送 | `Connecting` → `Waiting` → `Sending` → `Completed` | 收到所有获准条目的回执 |
| 接收 | `Waiting` → `Receiving` → `Completed` | 已保存所有获准文件，或已收齐并校验文本，回执已发出 |

其他终态为 `Rejected`、`Cancelled` 和 `Failed`。**进度达到 100% 仍可能在等回执。** 发送方在数据帧刷出后累计字节，接收方在整块写入后累计。首块立即上报，之后每笔至少间隔 250 毫秒。状态变化即时上报。

### 扫描图与侧栏

扫描图和侧栏按完整设备 ID 汇总，同名设备互不影响。↑ 表示发送，↓ 表示接收，⇅ 表示双向同时传输。

```mermaid
flowchart LR
    Active{"收发中？"} -->|是| Rate["方向和汇总进度"]
    Active -->|否| Wait{"连接或等待中？"}
    Wait -->|是| Latest["最后登记的一笔"]
    Wait -->|否| Error{"有未清除的错误？"}
    Error -->|有| Red["最近的错误"]
    Error -->|无| Brief["最近的短时标记"]
```

- **错误标记**　失败、超时、发送被拒、对方取消或退出时显示红色标记。向同一设备发起新发送可清除旧标记，收到新请求不会清除。移除这笔新发送时，Rust 给此前已结束的记录加上 `hadLaterSend`，避免旧错误重现。
- **短时标记**　完成显示 5 秒，本机取消或主动拒收显示 3 秒，到期恢复常态。时间从首次进入终态的 `endedAt` 起算，刷新页面不重新计时。

### 标题栏与传输面板

标题栏角标显示进行中的笔数。有数据收发时，箭头变为总进度环。总进度和设备进度都只统计发送中、接收中的记录，按**已传字节之和 ÷ 获准字节之和**计算，分母为零时显示 0%。

Windows 默认使用[原生窗口按钮](../desktop-window/README.md#windows-原生窗口按钮)。在此模式下，传输和设置按钮位于系统按钮预留区左侧，收件弹窗的遮罩从标题栏下沿开始。窗口宽度不超过 600 px 时，面板在标题栏下方居中。

面板按开始时间倒序列出进行中的记录，按结束时间倒序列出已结束的记录。同一毫秒内，后登记的在前。每笔显示方向和大小，传输时显示百分比和最近约 2 秒的速度。连续 2 秒无新增字节时显示 `0 B/s`，中途停止的记录保留已传大小。

## 接入 Rust Core

```mermaid
flowchart TB
    UI["React · 桌面页面"] <-->|命令、快照与进度| App["Tauri · TransferRuntime"]
    subgraph Core["Rust Core"]
        Discovery["DiscoveryService"]
        Service["TransferService"]
    end
    App <-->|设备 ID 与候选地址| Discovery
    App <-->|任务与事件| Service
    Service <-->|分块读写| Files["本地文件"]
    Service <-->|分块读写| Text["内存中的纯文本"]
    Service <-->|每笔独立的 TLS 连接| Peer["对端 Core"]
```

桌面端在 Tauri 的 Tokio 运行时上启动服务。文件内容、本地路径和候选地址都留在 Rust 端。连接认证、分帧、回执和超时见[传输协议](protocol.md)。

| 环节 | Core 接口与调用约定 |
| --- | --- |
| 启动 | 在启用网络和时间驱动的 Tokio 运行时上调用 `TransferService::start`。发现与传输共用 `DeviceIdentity`，将 `Some(service.port())` 写入 `DiscoveryConfig.transfer_port` 后启动发现。 |
| 发送 | 按完整设备 ID 查询 [`transfer_candidates`](../device-discovery/README.md#发现与离线判定)，将 ID、候选地址和 `OutgoingItem` 清单交给 `send_candidates`。单地址可用 `send`。每项提供类型、大小和 `AsyncRead` 数据源。成功入队后返回传输 ID。 |
| 接收 | `TransferEvent::Incoming` 提供经握手验证的 `peer_id` 和清单。为选中的每项提供含原序号和 `AsyncWrite` 的 `IncomingItem`，调用 `Incoming::accept`。空选等同 `reject`。句柄只能用一次，返回值表示决定是否已递交。 |
| 结束 | `cancel(id)` 取消指定会话。桌面退出时先停止发现，再调用 `shutdown()` 停止接入、尽力通知对端并等待资源释放。 |

回调在会话任务内同步执行，桌面端把事件送入队列后立即返回。若需逐项交付，自定义写入端应在自身的 `shutdown` 成功返回前完成发布，提前释放时清理临时数据。

## 桌面端实现

### 发送与重发

```mermaid
flowchart TB
    Pick["系统选择框"] -->|所选路径| Check["检查文件并读取大小"]
    Drop["拖放"] -->|凭 dropId 取暂存路径| Check
    Retry["重新发送"] -->|凭 transferId 取原路径| Check
    Check --> Find["查询设备的最新候选地址"]
    Find --> Submit["Core 校验清单并尝试入队"]
    Submit -->|成功| Record["用新 ID 登记发送"]
    Submit -->|失败| Keep["保持原记录不变"]
```

如果选了文件夹、文件不可读、文件名违反[协议约束](protocol.md#校验与会话结束)、清单超过单帧上限或没有可用端口，整批都不发送。发送长度以打开文件时的大小为准，后续追加的内容不会发送，提前读到文件末尾则报告读取失败。

重发前，队列复核旧记录的状态、设备 ID 和路径。只有入队成功才用新记录替换旧记录，后续失败记在新 ID 上。

- **拖放**　`file-drag` 只传阶段、CSS 像素坐标、文件数、文件夹标志和拖放序号。悬停仅在坐标变化时推送。只有松开时带 `dropId`，Rust 只暂存最近一次有效松开的路径，取用一次即失效。新的进入、松开或离开会清空旧暂存，迟到的目录检查结果会被丢弃。
- **缓冲**　等待确认时仅保留文件句柄，首次读取才分配 1 MiB 的 `BufReader`。它合并磁盘读取以减少线程调度，Core 仍按最多 64 KiB 分块读取。每个文件发完即释放数据源，Tokio 另有内部缓冲。接收端写入受阻时最多预读一帧，缓冲占满后，后续取消帧也要等写入恢复才能读到。

### 接收请求

桌面端拒绝空清单、多段文本、文件与文本混发、文本长度无效或传输 ID 重复的请求。确认框用已验证的设备 ID 和请求中的平台生成来源名称。待确认记录的 `pending` 包含截止时间 `expiresAt`，只有文件请求另带文件清单。

接收文件时先校验原序号，再为所选文件创建临时文件。序号无效或创建失败（`saveFailed`）时，期限内仍可答复。

临时文件与目标文件同目录，保存时只需改名。接收前不预查剩余空间，磁盘写满时按保存失败处理。应用独占创建占位文件以避免重名。若其他程序在占位文件关闭后、改名前替换该路径，新文件可能被覆盖。

### 文本交付与清理

发送端按完整设备 ID 重新查询地址，将 UTF-8 字节作为内存数据源。入队后页面释放草稿，发送结束或中断后释放数据源。接收端按清单原序号在内存中收齐声明的字节，在写入端关闭时校验整段 UTF-8，校验失败不会发出成功回执。接收文本不依赖下载目录。

每次接受只发起一条命令。队列按传输 ID 在 Core 报告 `Completed` 后交付一次正文，其他终态丢弃缓冲。剪贴板写入在队列外完成。只有预填、提交编辑内容、查看、复制失败回退或手动复制全文时，正文才跨越页面与 Rust 的边界。直接发送和直接复制成功时，页面不经手正文。页面刷新可恢复待确认请求和记录，不会再次执行已提交的复制或重新打开已接收的正文。

正文不进入传输快照、进度、错误、日志、临时文件或浏览器持久存储。查看框关闭时释放正文引用。未移除的记录仍占用元数据空间，释放正文不保证进程工作集立即回落。

### 命令与参数

| Tauri 命令 | 页面传入 | 处理规则 |
| --- | --- | --- |
| `transfer_pick_and_send` | `deviceId` | 打开系统多选框，取消时返回 `null` |
| `transfer_read_clipboard` | 无 | 打开编辑框时读取一次可预填的纯文本 |
| `transfer_send_text` | `deviceId, text` | 校验编辑内容，入队后返回传输 ID |
| `transfer_send_clipboard` | `deviceId` | Rust 读取剪贴板并发送，返回传输 ID |
| `transfer_accept_text` | `transferId, action` | `copy` 成功只返回 `{ kind: "copied" }`。选择 `view` 或复制失败返回 `{ kind: "view", text, copyFailed }` |
| `transfer_copy_text` | `text` | 手动复制全文，失败时保留查看框供重试 |
| `transfer_send_drop` | `dropId, deviceId` | 错号、过期或重复取用返回 `staleDrop`，错号不消耗当前暂存 |
| `transfer_respond` | `transferId, indices` | 非空列表只用于按原序号接收文件。空列表拒绝文件或文本请求。重复或未知序号返回 `invalidIndex`，请求失效返回 `requestExpired` |
| `transfer_cancel` | `transferId` | 状态不允许时返回 `cancelDenied`，驱动已停止时返回 `cancelFailed` |
| `transfer_retry` | `transferId` | 不可重发或无原路径时返回 `retryDenied` |
| `transfer_reveal` | `transferId` | 仅已完成且有保存路径的接收记录可定位，其余返回 `revealDenied`。文件移走或删除返回 `fileMoved` |
| `transfer_dismiss` | 可选 `transferId` | 省略 ID 清除全部已结束记录，指定进行中或未知 ID 返回 `dismissDenied` |
| `transfer_snapshot` | 无 | 返回本次运行的完整快照 |

批量操作只处理触发时收集的传输 ID。命令返回前禁用对应操作。菜单开关和焦点移动不触发 IPC。

命令失败时返回 `code`，文件名过长或文件不可读时另带 `fileName`。[错误提示](../../apps/desktop/src/i18n/errors.ts)随页面语言切换。

### 页面同步

页面打开或刷新时先订阅事件，再读快照。状态变化时推送全部记录，进度更新只传 ID 和累计字节。

```mermaid
sequenceDiagram
    participant UI as React 页面
    participant App as Tauri 桌面端
    participant Core as Rust Core
    Note over UI: 先订阅两类事件
    UI->>App: transfer_snapshot
    App-->>UI: 完整快照（sequence、records）
    Core->>App: 新请求或状态变化
    App-->>UI: transfers-changed（新快照）
    loop 传输期间
        Core->>App: 累计进度
        App-->>UI: transfer-progress（transferId、transferredBytes）
    end
    Core->>App: 终态
    App-->>UI: transfers-changed（含 endedAt）
```

新增或移除记录、状态变化时，快照序号 `sequence` 递增。页面只接受序号更大的快照。进度事件只更新已知且未结束的记录，累计字节只增不减。字节数用十进制字符串传递，时间戳为 Unix 毫秒。

记录按 `kind` 区分 `text` 和 `files`。只有文件记录包含文件名和数量。`fileCount` 保留原文件数，`acceptedCount` 初始为 `null`。接收方成功递交接收决定、发送方进入 `Sending` 时，各自更新获准数和获准总字节 `totalBytes`。接收记录的 `firstFileName` 改为所选文件中原序号最小者的原名。

### 目录与测试配置

| 启动进程环境变量 | 用途 |
| --- | --- |
| `LOCAL_FIRST_DOWNLOAD_DIR` | 覆盖系统「下载」目录，显式空值会导致保存失败 |
| `LOCAL_FIRST_TEST_PICK_FILES` | 用 JSON 路径数组代替系统选择框，`[]` 模拟取消 |

## 验证范围

### Windows 11 x64 本机验收

| 环境 | 已验证 |
| --- | --- |
| Rust Core | 认证、候选地址、部分接收、回执、超时、并发上限和独立取消。两个 Core 进程通过发现公告建立连接并逐字节校验。 |
| Debug、开发模式、Release | 启动监听、发现公告、退出与端口释放。 |
| Debug 与 Release | 双实例全收与部分接收、双向传输、进度汇总、设备菜单、等待时撤回、传输中取消及正常退出。取消后保留已保存文件并清理未完成项。原生窗口按钮下，明暗主题的传输面板在 320、540、600、601 和 800 px 宽度下均通过布局检查。 |
| Debug | 端口占用时回退、模拟换网后端口不变、刷新恢复记录。系统多选框、拒绝后重发、原文件丢失、排队超时、重名与非法字符处理和文件移走提示。侧栏和面板均在已有资源管理器窗口选中实际保存的文件。 |
| 拖放 | Release 双实例在 100% 缩放下用 Windows 原生拖放源向贴靠窗口的侧栏、最大化窗口的扫描图投放单个文件，收件内容逐字节一致。WebView2 合成事件覆盖命中和提示，Rust 测试覆盖 125% 和 150% 坐标换算及序号失效。 |
| 文本 · Debug 与 Release | 双实例双向传输、草稿被文件和文本打断后恢复、查看期间排队满 60 秒、拒绝、撤回、断线及刷新不重放。下载目录被普通文件占用时仍可收件。WebView2 在 800 × 540、320 × 400 下检查了中英文、明暗主题、按钮顺序、焦点和键盘提示。 |
| 文本容量与清理 · Debug 与 Release | 拒绝空串和 1 MiB 加 1 字节的文本。交替收发、查看并关闭 100 笔各 1 MiB 的不同文本，跨帧表情完整。两端最终的 WebView 堆、快照、进度事件、浏览器本地与会话存储、进程输出中均未发现测试正文标记，下载和临时目录无新增文件。 |
| 剪贴板与输入法 · 隔离调试环境 | 双实例脚本在页面的 IPC 边界模拟剪贴板。另用进程内存替代剪贴板驱动验证 Rust 直发、直接复制只返回成功标记、模拟占用后回退查看及手动重试。WebView2 合成输入法事件验证了组词中按 `Ctrl+Enter` 不发送，提交后可发送。 |
| 旧端兼容 | Release 向 `3e2aa8c` 构建的 Windows Debug 旧端发送文本，发送方显示「对方已拒绝」，旧端没有弹出确认框、生成接收记录或保存文件。 |

仅选零字节文件、连接中取消、多笔重发及重发前文件大小或对端端口变化，主要由单元测试覆盖。

**尚未验证**

- Windows 系统剪贴板实际提供的网页、路径、纯图片、文件列表、空串、纯空白、表情、末尾换行和容量边界，以及占用时的系统行为、选区复制与粘贴快捷键、物理键盘和系统输入法。未对 Rust 进程做堆分析。
- macOS 的双实例文本互传、剪贴板读写和失败回退、下载目录不可用、排队、旧端兼容、正文清理、中英文明暗界面、两种窗口尺寸、焦点、快捷键和输入法。Windows 与 macOS 双向文本互传也未验证。
- Windows 上的大文件进度实际流畅度、资源管理器关窗后重新定位、物理键鼠打开菜单与切换窗口、任务栏提醒和防火墙提示。
- 从资源管理器拖入单个文件、多个文件和文件夹时，不同 DPI 下扫描图及展开、折叠侧栏的命中和提示。
- 双机掉线后的进度与取消、千兆局域网吞吐、Windows 与 macOS、麒麟 V10 互传，以及后两者的系统文件选择和定位。另需验证 macOS 本地网络权限及麒麟 V10 aarch64 的 `aws-lc-rs` 构建与 AES 硬件加速。

### Release 回环性能

| 测试 | 吞吐 | 工作集 |
| --- | --- | --- |
| [双桌面实例](../../apps/desktop/tests/transfer-load.mjs)单向传输 1 GiB | 每方向 3 轮，中位数 A→B 约 1135 MiB/s，B→A 约 1144 MiB/s | 发送端约 32 MiB，接收端约 29.6–29.8 MiB |
| 双桌面实例双向各传 1 GiB | A→B 约 871 MiB/s，B→A 约 902 MiB/s，总耗时约 1176 毫秒 | 单进程采样峰值约 32.8 MiB |
| [Core 单进程](../../crates/core/src/transfer/load_tests/windows.rs) | 64 MiB、256 MiB、1 GiB 各 3 轮均逐字节校验通过，1 GiB 中位数约 779 MiB/s | 收发共用进程，三档峰值中位数均约 8.4 MiB |

桌面进程基线约 28–30 MiB，每 50 毫秒采样一次，可能漏掉短峰。完成时间有约 35 毫秒轮询误差。页面进度约每秒 4 次，每次约 80–85 字节。

[文件读取对照测试](../../apps/desktop/src-tauri/tests/transfer_read.rs)在同机热缓存下比较直接读取和桌面按需缓冲。直接读取的两轮中位数为 374、386 MiB/s，按需缓冲为 372、378 MiB/s。部分配对中缓冲读取略慢。以上结果仅反映本机回环。

### 复验方法

在仓库根目录运行 Core 测试和 Windows 回环压测。

```powershell
cargo test --locked -p local-first-core
cargo test --locked --release -p local-first-core transfer::load_tests::windows::compare -- --exact --ignored --nocapture
```

[桌面验收脚本](../../apps/desktop/tests/discovery-sync.mjs)的 `--pair` 和 `--text` 直接启动两个桌面实例，可省略 Core 测试程序路径。其余场景先运行 `cargo test --locked -p local-first-core --lib --no-run` 获取该路径，作为脚本的首个参数。Debug 可执行文件需要本机 Vite，Release 运行前需关闭 Vite。

```text
node apps/desktop/tests/discovery-sync.mjs <Core 测试程序路径> <验收参数>
node apps/desktop/tests/discovery-sync.mjs --pair release
node apps/desktop/tests/discovery-sync.mjs --text release
```

| 场景 | 验收参数 |
| --- | --- |
| 端口与请求、发送、接收、重发、拖放、双实例综合流程 | `--transfer`、`--send`、`--receive`、`--resend`、`--drop`、`--pair-flow`，每次选一项 |
| 双实例互传、进度、取消、菜单、面板 | `--pair`、`--progress`、`--cancel`、`--menu`、`--panel` 任选一项，后接 `debug-exe` 或 `release` |
| [双实例文本互传](../../apps/desktop/tests/text-transfer.mjs) | `--text debug-exe` 或 `--text release`。剪贴板由测试页面隔离模拟 |
| 双实例 1 GiB 性能 | `--pair-load release` |

## 实现入口

- **Rust Core**　[服务与事件](../../crates/core/src/transfer/service.rs) · [条目读写](../../crates/core/src/transfer/item.rs) · [双进程回环测试](../../crates/core/src/discovery/loopback_tests/transfer_process.rs)
- **Tauri**　[桌面命令](../../apps/desktop/src-tauri/src/transfer.rs) · [队列](../../apps/desktop/src-tauri/src/transfer/queue.rs) · [拖放](../../apps/desktop/src-tauri/src/transfer/drag.rs) · [发送源](../../apps/desktop/src-tauri/src/transfer/source.rs) · [确认](../../apps/desktop/src-tauri/src/transfer/receive.rs) · [保存](../../apps/desktop/src-tauri/src/transfer/download.rs)
- **React**　[快照订阅](../../apps/desktop/src/transfer.ts) · [设备进度](../../apps/desktop/src/peer-progress.ts) · [确认框](../../apps/desktop/src/receive-dialog.tsx) · [传输面板](../../apps/desktop/src/transfer-panel.tsx)
- **文本**　[剪贴板](../../apps/desktop/src-tauri/src/transfer/clipboard.rs) · [接收缓冲](../../apps/desktop/src-tauri/src/transfer/text.rs) · [草稿与收件状态](../../apps/desktop/src/text-flow.ts) · [编辑、确认与查看](../../apps/desktop/src/text-dialog.tsx)
