# 局域网数据传输

Rust Core 在局域网内收发文字和文件。一笔请求可混合多个条目，接收方可全收、部分接收或拒绝。桌面应用启动后在 Tauri 的 Tokio 运行时上监听传输端口，把实际端口写入发现公告。入站文件请求按到达顺序登记，由本机逐笔确认；页面只提交全部序号或空列表。退出时先停止发现，再等待传输服务通知对端并释放监听。[传输协议](protocol.md)

## 收发流程

```mermaid
sequenceDiagram
    participant S as 发送方 Core
    participant R as 接收方 Core
    participant A as 接收端调用方
    S->>R: 建立 TLS 连接，发送 offer
    R->>A: Incoming（条目清单）
    alt 接收全部或部分条目
        A-->>R: accept（提供所选条目的落地端）
        R-->>S: accept（获准序号）
        par 发送数据
            S->>R: 按序发送获准条目的数据块
        and 逐项回执
            Note over R: 写足字节，刷新并关闭落地端
            R-->>S: itemReceived
        end
        Note over S,R: 发送方收齐回执，接收方发完回执后各自完成
    else 拒绝
        A-->>R: reject
        R-->>S: reject
    end
```

Core 分块读写，落地端写入受阻时最多前读一帧，以限制缓冲大小。缓冲占满时，后续的取消帧要等落地端能继续写入才会被读到。零字节条目省略数据块，关闭落地端后照常回执。

## 接入 Rust Core

1. 用同一份 `DeviceIdentity` 启动传输和发现服务。`TransferService::start` 使用启用了网络和时间驱动的 Tokio 运行时。将 `Some(service.port())` 填入 `DiscoveryConfig.transfer_port`，使公告携带实际监听端口。[设备发现与候选地址](../device-discovery/README.md#发现与离线判定)
2. 用目标设备的完整 ID 获取 `transfer_candidates`，将 ID、候选地址和 `OutgoingItem` 清单传给 `send_candidates`。每项提供条目类型、字节数和 `AsyncRead` 数据源。已知单个地址与端口时可用 `send`。入队成功后返回传输 ID。
3. 接收方通过 `TransferEvent::Incoming` 取得清单和经握手认证的对端 ID。为每个选中条目构造含原序号和 `AsyncWrite` 落地端的 `IncomingItem`，交给 `Incoming::accept`。空选等同于 `reject`。答复句柄只用一次，返回值表示答复是否已递交。[服务接口](../../crates/core/src/transfer/service.rs)

`cancel(id)` 按传输 ID 取消。`shutdown()` 停止接入并等待监听与会话释放。取消或失败时，Core 释放未完成的落地端，保留已完成条目。

页面通过无参数命令 `transfer_snapshot` 读取本次运行的收发记录。快照含递增序号 `sequence` 和 `records`。新建、状态变化或移除记录时，主窗口收到 `transfers-changed` 完整快照；进度事件 `transfer-progress` 只带传输 ID 和累计字节。字节字段用十进制字符串编码。获准文件数未知时为 `null`。记录首次进入终态时写入 `endedAt`，单位为 Unix 毫秒；未结束的记录省略该字段。刷新后页面仍用原来的 `endedAt` 计算结束标记剩余展示时间，不按刷新时刻重算。页面只接受序号更大的快照，忽略未知 ID 和更小的进度值。

扫描图标题行右侧常驻「发送文件」按钮。未选设备时按钮置灰，悬停提示先选设备或直接拖放；选中后可用鼠标或键盘打开系统多选框。页面用 `transfer_pick_and_send` 并只传 `{ deviceId }` 发起发送。Rust 以主窗口为父窗口打开系统多选框；用户取消时返回空，不创建传输。启动进程可设置 `LOCAL_FIRST_TEST_PICK_FILES` 为 JSON 路径数组，让选择框直接返回这些路径，空数组等同取消。路径、文件内容和候选地址都不进入页面。本轮只发送文件。发送前按选择顺序整批检查：含文件夹、无法读取、文件名不是有效 UTF-8 或超过 255 字节、清单超出单帧 1 MiB、对方没有带端口的候选地址时，不创建传输并返回对应原因，其中无端口时提示「对方不在线，或对方版本不支持接收」。通过后按完整设备 ID 查询最新候选地址，交给 Core 入队；成功才登记发送记录并推送快照。

入站请求到达后，桌面用握手验证过的设备 ID 和请求中的平台生成展示名，不使用对方自报的名称。只接受非空纯文件清单；空清单、混入文字或重复传输 ID 的请求直接拒绝，不覆盖已有记录。待确认记录附带原序号、文件名、十进制字节和到期时间。页面按到达顺序只展示队首确认框，列出原文件名和大小，显示「保存到「下载」」和倒计时；本轮「接收」提交全部序号，「拒绝」提交空列表。多个请求排队时标题提示还有几个在等待。窗口不在前台时请求任务栏提醒。`transfer_respond` 只接受传输 ID 和序号列表：空列表等同拒绝，重复或未知序号返回错误且保留答复权。答复句柄只用一次。启动进程可设置 `LOCAL_FIRST_DOWNLOAD_DIR` 覆盖保存目录，未设置时写入系统「下载」；显式空值报错。每个文件先在同一目录写成 `.lfpart` 临时文件，写足并关闭落地端后按 Windows 规则清洗文件名、独占编号并改名发布。准备失败返回「保存失败」且仍可拒绝；超时、对端离开或答复失效时删除未发布临时文件，已发布文件保留。写满磁盘按保存失败结束并清理未完成项。进程崩溃时保存目录可能残留 `.lfpart`。收到的文件不加网络来源标记。

文件保存位置、重名和临时数据由调用方处理。需要按条目原子交付时，落地端在自身的 `shutdown` 成功返回前发布，提前释放时清理暂存内容。[落地端接口](../../crates/core/src/transfer/item.rs)

## 状态与进度

| 角色 | 正常状态顺序 |
| --- | --- |
| 发送方 | `Connecting` → `Waiting` → `Sending` → `Completed` |
| 接收方 | `Waiting` → `Receiving` → `Completed` |

状态变化即时上报，其他终态为 `Rejected`、`Cancelled` 和 `Failed`。进度只计获准条目的净字节，发送方在数据帧刷出后累计，接收方在整块写入后累计。首块完成立即上报，之后同一笔传输的两次进度至少间隔 250 毫秒。传输结果以终态为准。

扫描图和侧栏按完整设备 ID 显示同一汇总状态。正在传输优先，进度按各笔获准条目的 `totalBytes` 与 `transferredBytes` 合计，不从文件数推算；双向同时进行时显示 ⇅。其次显示最后登记的连接中或等待确认。失败优先于完成和本端取消：发送被拒、超时、失败以及对方取消或退出会保留红色标记，直到对该设备发起新的发送；新入站不会清除旧错误。送达或接收完成后保留 5 秒，本端取消和本机主动拒收显示对应文案并在 3 秒后恢复，不显示红色感叹号。截止时间取记录首次进入终态的 `endedAt`，刷新后沿用原截止点。

## 验证范围

Windows 11 x64 本机通过了认证、部分接收、回执、超时、并发限额和独立取消测试。两个 Core 进程在回环上从发现公告取得地址，完成传输和逐字节校验。[双进程回环测试](../../crates/core/src/discovery/loopback_tests/transfer_process.rs)

桌面在 Debug 可执行文件、`pnpm tauri dev` 和 Release 下都会监听传输端口。回环验收覆盖：默认 `45679` 被占用时公告回退后的端口；换网、离线后重试仍公告原 TCP 端口；独立 Core 对端按公告地址完成握手并发出请求后，桌面登记待确认记录，主动拒绝后对端收到 `declined`；刷新后仍保留该拒绝记录；实例退出后该监听端口释放并可重新绑定。页面刷新后重新订阅并读取快照。状态映射、未知 ID 和进度单调由构造事件的单元测试覆盖。

扫描图和侧栏按设备汇总收发方向、进度和结束标记，进度事件只更新对应设备。发送中显示「↑」和整数百分比，接收中显示「↓」和整数百分比，双向同时进行显示 ⇅，零总量为 0%，完成只看终态。`--progress debug-exe` 和 `--progress release` 用可控 DOM 事件复验同名设备隔离、乱序进度、加权汇总、完成与取消恢复，以及 800×540 和 320×400 下的进度环几何与明暗主题角标色；再用独立 Core 对端做双向实传并逐字节校验。`--send` 让桌面实例向独立 Core 对端发送含零字节文件的一批文件：对端接受后逐字节校验，另一笔拒绝后侧栏显示「对方已拒绝」；取消选择不留记录；对端公告不带端口时提示无法接收。`--transfer` 让独立 Core 对端向桌面发出文件请求，桌面主动拒绝后对端收到 `declined`。`--receive` 让独立 Core 对端向桌面发送含重名、保留名和非法字符的三个文件，页面确认框接收后逐字节校验保存结果；另一轮两笔请求中先拒绝队首，再等待第二笔按原期限超时，并确认刷新后不重播旧提示。Debug 可执行文件已完成上述发送、实收、超时和进度验收。开发与 Release 生命周期复验了发现、退出和端口释放；Release 另复验了 `--progress`。开发模式未重跑 `--receive` 与 `--progress`。任务栏闪烁、真实系统多选框、资源管理器拖放、macOS 和麒麟 V10 尚未在本阶段验证。

Windows Release 回环对 64 MiB、256 MiB、1 GiB 各测 3 次，九次均通过逐字节校验。1 GiB 的吞吐中位数约 779 MiB/s。峰值工作集按收发两端所在的进程统计，三档中位数均约 8.4 MiB。[回环压测](../../crates/core/src/transfer/load_tests/windows.rs)

实机待验证项包括千兆局域网双机吞吐、Windows 防火墙对 TCP 监听的放行提示、麒麟 V10 aarch64 上的 `aws-lc-rs` 构建与 AES 硬件加速，以及 macOS 本地网络权限对 TCP 连接的影响。

在仓库根目录运行 Core 常规测试或 Windows Release 回环压测。

```powershell
cargo test --locked -p local-first-core
cargo test --locked --release -p local-first-core transfer::load_tests::windows::compare -- --exact --ignored --nocapture
```
