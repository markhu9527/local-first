# T03 确认接收并保存到下载目录 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Windows 桌面按到达顺序逐笔确认文件请求，全部接收时安全保存到「下载」，拒绝、超时或失败时向双方报告真实结果。

**Architecture:** 复用 [T02](file-transfer-t02.md) 的单消费者队列、快照、侧栏与独立 Core 对端。Rust 持有一次性答复句柄和文件句柄，React 只根据快照展示队首并提交原序号。Core 负责 60 秒裁决，每个落地端在 `shutdown` 成功前发布，整笔结果由 Core 终态决定。

**Tech Stack:** Rust 2024、local-first-core、Tauri 2、Tokio、tempfile 3、Serde、React 19、TypeScript、Node.js 22.22.2、WebView2。

**Spec:** [T03](file-transfer-tasks.md#t03-确认接收并保存到下载目录) · [接收确认及保存](../specs/file-transfer-design.md#接收确认) · [接收流程及页面接口](../specs/file-transfer-design.md#接收流程) · [状态文案](../specs/file-transfer-design.md#状态文案) · [原型](../specs/file-transfer-prototype.html) · [协议](../protocol.md) · [Windows 基线](../../init_design.md#windows-验收)

## Global Constraints

- 实施顺序仅依赖已通过的 T01，并复用当前基线已有的 T02 单消费者队列、快照、侧栏与独立 Core 对端。保留 `transfer_pick_and_send`、发送检查和测试。只做 T03，页面只交全部序号或空列表。复选框、发送方获准序号和双桌面互传归 T04，汇总归 T05，取消操作、重发、面板与打开目录均留给后续任务。
- 仅文件。沿用单帧 1 MiB、文件名 1 至 255 字节、64 KiB 数据块、每笔进度至少间隔 250 毫秒。Core 保留 60 秒本端决定与 65 秒发送端等待，不改协议。
- `transfer_snapshot`、`transfers-changed` 共享递增序号，`transfer-progress` 只传 ID 和累计字节。字节均为十进制字符串，时间为 Unix 毫秒。保持一次订阅、主窗口来源校验和原权限。
- 文件路径不经过页面。仅启动方可设 `LOCAL_FIRST_DOWNLOAD_DIR`、`LOCAL_FIRST_IDENTITY_DIR`、`LOCAL_FIRST_TEST_PICK_FILES`。不增加插件，Core 不依赖 Tauri。
- 按序实施，按任务暂存和提交。总清单由协调者维护。只更新已有行为说明和实测结论。

## Review Focus

1. 重名、清洗后撞名和并发保存时，已有文件与新文件的内容都不丢失（Task 2）。
2. 零字节、短写、末块在途或改名失败时，关闭 Windows 句柄，清理本笔临时文件并保留已发布项（Task 2）。
3. 伪造 `senderName`、文字混入、非连续序号和重复提交不能误导用户或消耗另一笔答复（Task 1、3）。
4. 准备文件期间超时或对端断开，迟到的决定不能发布文件、改写终态或弹回旧请求（Task 3）。
5. 排队、刷新、切换队首及浏览器计时器暂停后，按原期限显示，只提示新发生的超时（Task 4）。

---

## 文件分工与 Windows 复验

`identity.rs` 公开现有命名规则。`transfer/download.rs` 管同目录暂存和发布，`transfer/receive.rs` 管答复，`transfer/queue.rs` 顺序处理命令与事件，`transfer/records.rs` 扩充待确认快照，`transfer.rs` 接线。`transfer.ts` 复用状态映射和订阅，`receive-dialog.tsx` 展示队首。`discovery-sync.mjs` 继续驱动 `peer_child` 和真实窗口。

在仓库根目录用独立 PowerShell 进程执行。首次运行 `pnpm install --frozen-lockfile` 和 `cargo fetch --locked --target x86_64-pc-windows-msvc`。按[端口说明](../../device-discovery/README.md#验证范围)，本机 1420 被排除，以下设置仅限当前进程，不改 WinNAT、系统配置或默认端口。每次“重建夹具”执行以下整段，预期两次构建退出 0 且 `$peer` 指向本轮 Core 测试程序。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15672'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15672"}}'
$sync = 'apps/desktop/tests/discovery-sync.mjs'
cargo build --locked -p local-first
if ($LASTEXITCODE -ne 0) { throw 'Debug 构建失败' }
$rows = cargo test --locked -p local-first-core --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw 'Core 测试程序构建失败' }
$peer = $rows | ForEach-Object { ConvertFrom-Json -InputObject $_ } |
  Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable } |
  Select-Object -Last 1 -ExpandProperty executable
if (!$peer -or !(Test-Path -LiteralPath $peer)) { throw '未找到 Core 测试程序' }
```

执行 Debug 脚本前，在另一终端运行 `pnpm --dir apps/desktop dev --port 15672`，等 `http://127.0.0.1:15672` 就绪。`--acceptance dev` 和 `--acceptance release` 的启动顺序见 Task 4。

### Task 1: 公开按平台与设备 ID 生成展示名的函数

**Files:**
- Modify: `crates/core/src/identity.rs`
- Test: `crates/core/src/identity/tests.rs`

**Interfaces:**
- Consumes: `Platform::label(self) -> &'static str`、`DeviceIdentity::device_id(&self) -> &str`。
- Produces: `local_first_core::identity::format_name(platform: Platform, id: &str) -> String`，`DeviceIdentity::display_name(&self) -> String` 继续复用它。

- [ ] **Step 1: 写测试。** 在 `verified_peer_name` 中加载临时身份 `local`，保留 `platform_names` 的全平台断言。

```rust
assert_eq!(format_name(local.platform(), local.device_id()), local.display_name());
assert_eq!(format_name(Platform::Windows, "K7QDA"), "Windows · K7QD");
assert_eq!(format_name(Platform::Unknown, "甲乙"), "未知设备 · 甲乙");
```

- [ ] **Step 2: 验红。** `cargo test --locked -p local-first-core --lib identity::tests::verified_peer_name` 在 `&id[..4]` 切开 UTF-8 字符时失败。
- [ ] **Step 3: 公开原函数。** 在 `identity.rs` 改为 `pub fn format_name(platform: Platform, id: &str) -> String`，用 `id.chars().take(4)` 拼成「平台 · 前四字符」。文档注明调用方传握手 ID，函数只负责格式化。
- [ ] **Step 4: 验绿。** `cargo test --locked -p local-first-core --lib identity::tests::` 全过，Task 3 由桌面跨 crate 调用确认可见性。
- [ ] **Step 5: 提交名称接口与测试。**

```powershell
git add -- crates/core/src/identity.rs crates/core/src/identity/tests.rs
git commit -m "feat: 公开按平台和设备 ID 生成展示名的函数"
```

### Task 2: 同目录暂存、独占编号与关闭后发布

**Files:**
- Create/Test: `apps/desktop/src-tauri/src/transfer/download.rs`
- Modify: `apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock`

**Interfaces:**
- Consumes: `tokio::io::AsyncWrite`、`tempfile::Builder::tempfile_in`、`IncomingItem { index: u32, sink: Box<dyn AsyncWrite + Unpin + Send> }`。Core 的 `ItemSink::finish` 已按顺序调用 `flush`、`shutdown`。
- Produces: `download::DownloadSink::create(dir: &Path, id: Uuid, index: u32, name: &str, size: u64, cleanups: Cleanups) -> io::Result<Self>`，实现 `AsyncWrite + Unpin + Send`。`name` 为 Core 校验过的单个文件名。`download::Cleanups = Arc<Mutex<tokio::task::JoinSet<()>>>` 仅跟踪仍有在途写入的清理任务。

- [ ] **Step 1: 写清洗与编号测试。** 在 `transfer.rs` 声明 `mod download;`。沿用 T02 桌面端 Tokio，确保启用 `fs`、`io-util`、`rt`、`macros`。将已锁定的 `tempfile = "3"` 作为桌面普通依赖，已有开发依赖则移入。`windows_names` 断言如下。

```rust
assert_eq!(candidate("a<>\"|?*.txt. ", 0), "a______.txt");
assert_eq!(candidate("... ", 0), "_");
for n in ["CON", "nul.txt", "COM1.a.b", "lPt9", "AUX", "prn.log"] {
    assert_eq!(candidate(n, 0), format!("_{n}"));
}
assert_eq!(candidate("COM10.txt", 0), "COM10.txt");
assert_eq!(candidate("a.tar.gz", 2), "a.tar (2).gz");
assert_eq!(candidate(".env", 1), ".env (1)");
assert!(candidate(&"中".repeat(85), 1).len() <= 255);
```

- [ ] **Step 2: 写真实落地测试。** 每项用独立的 `tempdir()` 和 `Cleanups::default()`，用 `AsyncWriteExt` 驱动落地端。`dir` 为目录路径，`part` 为创建后列出的唯一临时路径，`dst` 为预期正式路径。

```rust
// publishes_on_shutdown，声明 3 字节
sink.write_all(b"abc").await.unwrap();
sink.flush().await.unwrap();
assert!(part.to_string_lossy().contains(&id.to_string()));
assert_eq!(part.extension().unwrap(), "lfpart");
assert!(!dst.exists());
sink.shutdown().await.unwrap();
sink.shutdown().await.unwrap();
assert_eq!(std::fs::read(&dst).unwrap(), b"abc");
assert!(!part.exists());
#[cfg(windows)] {
    use std::os::windows::fs::OpenOptionsExt;
    assert!(std::fs::OpenOptions::new().read(true).share_mode(0).open(&dst).is_ok());
}
// short_or_dropped，先按上例发布 dst，再向声明 2 字节的 short 写 1 字节
assert!(short.shutdown().await.is_err());
drop(short);
assert!(!short_part.exists() && !short_dst.exists());
assert_eq!(std::fs::read(&dst).unwrap(), b"abc");
```

  `zero_and_abort` 对空文件直接关闭，断言 `assert_eq!(std::fs::metadata(dst).unwrap().len(), 0)`。再对另一文件写一块后不刷新直接 drop，等清理集合耗尽（上限 2 秒），断言 `assert!(!part.exists() && !other_dst.exists())`。`publish_failure` 对 0 字节落地端在关闭前移除临时源，连续两次断言 `assert!(sink.shutdown().await.is_err())`，再断言 `assert!(!dst.exists())`，避免改名失败被当成已完成。
- [ ] **Step 3: 写并发测试。** `concurrent_names` 预置 `a_.txt` 内容 `old`，两个独立线程各用当前线程 Tokio 运行时写 `a?.txt`、`a*.txt`，内容分别是 `1`、`2`，在 `shutdown` 前用 `Barrier::new(2)` 同步。读出 `a_ (1).txt` 与 `a_ (2).txt` 的内容并排序。

```rust
assert_eq!(std::fs::read(dir.join("a_.txt")).unwrap(), b"old");
assert_eq!(contents, [b"1".to_vec(), b"2".to_vec()]);
assert_eq!(std::fs::read_dir(dir).unwrap().count(), 3);
```

- [ ] **Step 4: 验红。** `cargo test -p local-first transfer::download::` 允许更新桌面依赖锁项，应缺少 `candidate` 和 `DownloadSink`。
- [ ] **Step 5: 实现 `candidate(name: &str, n: u32) -> String`。** 将 `<>"|?*` 逐个替换为 `_`，裁掉末尾的点和空格，空名用 `_`。按首点前去尾空格的主名忽略大小写识别 `CON/PRN/AUX/NUL/COM1…9/LPT1…9`，前置 `_`。`n=0` 用清洗名，之后在末扩展名前追加 ` (n)`，点文件按无扩展名处理。为编号预留长度，按 UTF-8 字符边界缩短主名，必要时缩短扩展名，保留非空主名且不超过 255 字节。
- [ ] **Step 6: 实现落地端。** `create` 用 `tempfile::Builder` 在 `dir` 创建 `.{id}-{index}-<随机串>.lfpart`，`into_parts()` 拆分后用 `tokio::fs::File::from_std` 接管唯一读写句柄，分别持有 `Option<tokio::fs::File>` 和 `Option<TempPath>`，不另开读端。`poll_write` 按实际返回值累计写入量，拒绝超长，`poll_flush` 透传异步错误。`poll_shutdown` 等刷新完成并核对长度，取出并 drop 文件句柄后才调用 `publish`。Tokio 文件的 `shutdown` 本身只做 flush。只允许已发布态重复返回成功，短写、刷新和发布错误均保持失败。
- [ ] **Step 7: 实现 `publish(temp: tempfile::TempPath, dir: &Path, name: &str) -> io::Result<PathBuf>`。** 从 0 起用 `std::fs::File::create_new` 占位，仅遇 `AlreadyExists` 递增。关闭占位句柄，再用 `temp.persist(&dst)` 同目录替换自己的占位，失败删除自己的占位并传播 I/O 错误。发布与返回成功在同一次 `poll_shutdown` 内完成，避免取消后后台改名。早退只清本笔未发布项，先关文件再释放 `TempPath`。提前 drop 用 `file.try_into_std()` 取回句柄并关闭。若仍有在途写入，在 `cleanups` 中回收已结束任务，再加入只执行 `drop(file.into_std().await)` 和释放临时路径的任务。正常写入和发布不加此锁。
- [ ] **Step 8: 验绿。** `cargo test --locked -p local-first transfer::download::` 上述六项通过，Windows 可独占打开正式文件。`cargo test --locked -p local-first-core --lib transfer::single_tests::receive::` 中 `receipt_follows_finish`、`storage_failure_discards_prefix` 均通过。
- [ ] **Step 9: 提交落地端。** 锁文件仅在直接依赖实际变动时暂存。

```powershell
git add -- apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/transfer/download.rs apps/desktop/src-tauri/Cargo.toml Cargo.lock
git commit -m "feat: 在下载目录暂存文件并在关闭时独占编号发布"
```

### Task 3: 串行登记入站请求并按原序号答复

**Files:**
- Create/Test: `apps/desktop/src-tauri/src/transfer/receive.rs`
- Modify/Test: `apps/desktop/src-tauri/src/transfer/records.rs`、`apps/desktop/src-tauri/src/transfer/queue.rs`、`apps/desktop/tests/discovery-sync.mjs`
- Modify: `apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/main.rs`、`README.md`、`docs/init_design.md`、`docs/data-transfer/README.md`、`docs/device-discovery/README.md`

**Interfaces:**
- Consumes: Task 1 的 `format_name`、Task 2 的 `DownloadSink::create`、`Incoming` 的 `peer_id: String` 和 `offer: Arc<Offer>`、`Incoming::accept(self, items: Vec<IncomingItem>) -> bool`、`Incoming::reject(self) -> bool`、T02 的 `TransferSnapshot::apply(&mut self, event: TransferEvent) -> Option<Update>` 和队列。
- Produces: `#[tauri::command] pub(crate) async fn transfer_respond(app: tauri::AppHandle, state: State<'_, TransferRuntime>, transfer_id: Uuid, indices: Vec<u32>) -> Result<(), String>`。仅待确认入站记录附带 `pending?: { files: { index: number, name: string, size: string }[], expiresAt: number }`。

- [ ] **Step 1: 写记录与序号测试。** 在 `transfer.rs` 声明 `mod receive;`。`verified_offer` 构造 `Offer`，`sender_name="冒名"`，平台 Windows，握手 `peer_id` 为 `K7QD` 加 48 个 `A`。按清单原顺序放 `(7, "甲.bin", u64::MAX)`、`(2, "乙", 1)`。`selection_is_atomic` 复用该清单。

```rust
let r = TransferRecord::incoming(&peer_id, &offer, 1_000).unwrap();
let j = serde_json::json!(r);
assert_eq!(j["peer"]["displayName"], "Windows · K7QD");
assert_eq!(j["peer"]["deviceId"], peer_id);
assert_eq!(j["totalBytes"], "18446744073709551616");
assert_eq!(j["pending"], serde_json::json!({"expiresAt":61000,"files":[
  {"index":7,"name":"甲.bin","size":"18446744073709551615"},{"index":2,"name":"乙","size":"1"}]}));
assert!(!j.to_string().contains("冒名"));
let files = &offer.items;
assert!(select(files, &[]).unwrap().is_empty());
assert_eq!(select(files, &[2]).unwrap()[0].index, 2);
assert!(select(files, &[7, 7]).is_err() && select(files, &[0]).is_err());
```

  分别混入 `ItemKind::Text`、清空清单，断言 `assert!(TransferRecord::incoming(&peer_id, &offer, 0).is_none())`。`clears_pending` 对 `Receiving`、`Rejected(Timeout)`、`Failed(Io)` 和 `Cancelled` 分别检查 `assert!(json!(record).get("pending").is_none())`，发送记录同样省略该字段。
- [ ] **Step 2: 写答复竞态测试。** `late_prepare` 用两个临时身份和 `ListenConfig { interface: Ipv4Addr::LOCALHOST, port: 0 }` 启动两个 Core 服务，回调写入通道。发送单个零字节文件取得真实 `Incoming`，依次向同一消费者交付先到的 `Waiting`、`Incoming`，第一次选 `[0]` 后暂扣准备结果。注入该 ID 的 `Rejected(Timeout)` 再交还落地端，另轮用 `Failed(Io)`。测试结束关闭两端，禁止在 Core 新增公开测试构造器。

```rust
assert_eq!(snapshot.records.len(), 1);
assert!(duplicate.is_err()); // 准备中再次提交
assert!(late_result.is_err());
assert_eq!(snapshot.records[0].state, terminal);
assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
```

  `prepare_failure_retries` 令目标为普通文件以稳定触发建目录失败，断言 `assert_eq!(result.unwrap_err(), "保存失败")`、`assert!(snapshot.records[0].pending.is_some())`，随后同 ID 仍可拒绝。`elapsed_before_finish` 向 `Inbox::finish` 传入截止时刻，断言 `assert!(result.is_err())`、`assert_eq!(record.state, RecordState::Waiting)`，保留句柄等 Core 超时。
- [ ] **Step 3: 改造 `--transfer` 的旧拒绝断言。** `assertTransferStartup` 中保留占用 45679、`GO/OFFER`、`DECLINED` 与退出重绑。等待 `transfer_snapshot` 出现唯一 `waiting/receive` 记录 `r` 后，借 `cdp.evaluate` 调用 `window.__TAURI_INTERNALS__.invoke("transfer_respond", {transferId, indices})`，Node 侧包装为 `respond(transferId, indices)`。手工查询放在安装探针之前。

```js
assert.deepEqual(r.pending.files, [{index: 0, name: "样本.bin", size: "65539"}]);
assert.equal(r.pending.expiresAt - r.startedAt, 60_000);
await assert.rejects(respond(crypto.randomUUID(), []));
await assert.rejects(respond(r.transferId, [1]));
await assert.rejects(respond(r.transferId, [0, 0]));
await respond(r.transferId, []);
await assert.rejects(respond(r.transferId, []));
assert.deepEqual(ended.records[0].state, {kind:"rejected", reason:"declined"});
assert.equal("pending" in ended.records[0], false);
assert.deepEqual(probe.transfer, {active:[1, 1], reads:[ended], nativeListens:0});
```

  `ended` 为等到拒绝终态后的完整快照。两次刷新均核对该快照，替换 T01 的空记录预期。
- [ ] **Step 4: 验红。** 重建夹具后用原 Debug 程序运行 `node $sync $peer --transfer`，应因仍然自动拒绝而等不到待确认记录。`cargo test --locked -p local-first transfer::` 应缺入站记录与答复接口。
- [ ] **Step 5: 实现记录。** `records.rs` 增加 `OfferedFile { index: u32, name: String, size: u64 }`、`PendingOffer { files: Vec<OfferedFile>, expires_at: u64 }` 和带 `skip_serializing_if = "Option::is_none"` 的 `TransferRecord.pending: Option<PendingOffer>`。`PendingOffer` 使用 `rename_all = "camelCase"`，将 `serialize_bytes` 的 `&u128` 泛化到 `&impl std::fmt::Display` 以复用十进制编码，补齐所有发送构造处的 `pending: None`。`TransferRecord::incoming(peer_id: &str, offer: &Offer, started_at: u64) -> Option<Self>` 只接非空纯文件，按原顺序保留清单，`u128` 求和，首名和数量取自清单，获准数初始 `None`，累计 0，`expires_at = started_at + 60_000`。`DeviceInfo` 只用 `peer_id`、`offer.sender_platform` 和 Task 1 函数构造。`apply` 离开等待态时在同一次 `changed()` 中去掉 `pending`。
- [ ] **Step 6: 接入 T02 单消费者。** 在 `transfer.rs` 用 `Job::Incoming(Incoming, u64, std::time::Instant)` 取代无条件拒绝，两种时钟均在回调到达时采样。`queue.rs` 在 T02 的 `drive(rx, snapshot, submit, publish)` 后追加 `inbox: &mut Inbox`、`attention: impl FnMut()`，保留 `Start/Event/Stop` 并同步改测试调用。`receive.rs` 的 `Inbox` 按 `Uuid` 保存 `Incoming`、到达时刻加 60 秒的单调截止点、`preparing_bytes: Option<u128>`（`Some(0)` 也表示准备中）。未知 ID 的 `Waiting` 仍忽略，`Incoming` 才追加记录、保存句柄、推一次 `changed()`。空、混合或重复 ID 的请求直接 `reject`，不覆盖原记录。`Event` 离开等待态即移除相应句柄。`TransferRuntime` 与服务任务共享 `Cleanups`。`Stop` 后保持 `Inbox` 存活到 `service.shutdown().await` 返回，再短锁取走清理集合，锁外等到 `join_next().await` 返回 `None`。
- [ ] **Step 7: 加入窗口提醒。** `transfer.rs` 的 `attention` 在锁外通过 `app.run_on_main_thread` 查询 `get_webview_window("main")`，仅 `matches!(window.is_focused(), Ok(false))` 时调用 `request_user_attention(Some(tauri::UserAttentionType::Informational))`。提醒失败不改变记录或答复。
- [ ] **Step 8: 实现两段答复。** `receive.rs` 的 `select(files: &[Item], indices: &[u32]) -> Result<Vec<OfferedFile>, String>` 按原 `index` 建 `BTreeMap` 并逐项移除，重复或未知整批返回「无效的文件序号」，保留答复权。`queue.rs` 给 `Job` 增加下表两项，`reply` 是 `tokio::sync::oneshot::Sender`。`drive` 用 `Instant::now()` 调用 `Inbox::begin(&mut self, id: Uuid, indices: &[u32], now: Instant) -> Result<Vec<OfferedFile>, String>` 和 `Inbox::finish(&mut self, id: Uuid, items: io::Result<Vec<IncomingItem>>, now: Instant) -> Result<u128, String>`。所有过期、未知、非入站等待、准备中重复调用及已消费的请求返回「请求已失效」。

| Job 参数 | reply 载荷 | 处理 |
| --- | --- | --- |
| `Begin(Uuid, Vec<u32>, reply)` | `Result<Vec<OfferedFile>, String>` | 校验记录、句柄、单调期限和序号。空列表取走句柄调用 `reject()`，非空标记准备中，返回选中文件 |
| `Finish(Uuid, io::Result<Vec<IncomingItem>>, reply)` | `Result<(), String>` | 复查同笔仍在准备、等待且未到期。已失效则释放落地端，保留仍待 Core 裁决的句柄。建文件失败复位准备标志，返回「保存失败」。成功才取句柄调用 `accept(items)`，返回选择字节数给队列，外层答复 `Ok(())` |

  `accept/reject` 返回 `false` 视为失效。消费句柄即移除公开 `pending` 并推快照，成功提交接收时按选择重算 `total_bytes`，含纯零字节选择。两者均不自行合成 `Receiving`、`Completed` 或拒绝原因。等 Core 事件，终态不可回退。队列内不等文件 I/O，发布在快照锁外。
- [ ] **Step 9: 注册命令。** `main.rs` 追加 `transfer::transfer_respond`。`transfer.rs` 投递 `Begin`，空结果直接返回。非空时用 `std::env::var_os("LOCAL_FIRST_DOWNLOAD_DIR")`，未设置取 `app.path().download_dir()`，显式空值报错。`tokio::task::spawn_blocking` 调用 `receive::prepare(dir: &Path, id: Uuid, files: Vec<OfferedFile>, cleanups: Cleanups) -> io::Result<Vec<IncomingItem>>`，按需创建目录，再按原序号逐个构造 Task 2 落地端。整批任一失败释放已建项，目录解析或工作线程失败也走 `Finish(Err)`。两段均等待各自答复，通道关闭返回「请求已失效」，底层错误与路径留在 Rust。
- [ ] **Step 10: 验绿。** `cargo test --locked -p local-first transfer::` 覆盖原发送事件排序和新竞态，`cargo test --locked -p local-first-core --lib transfer::session::wait_tests::` 保持原超时语义。重建夹具，运行 `node $sync $peer --transfer` 与 `node $sync $peer --send`，预期 `T01 desktop transfer passed`、`T02 desktop send passed`。
- [ ] **Step 11: 更新已有说明。** 根 README 和 `docs/init_design.md` 的当前能力摘要改为文件请求逐笔确认，保留发送和路线图。传输 README 说明身份来源、纯文件限制、一次性答复、待确认字段、目录覆盖、同目录发布与错误清理。发现 README 把 `--transfer` 写为主动拒绝、刷新与端口释放。
- [ ] **Step 12: 提交入站命令与验收。**

```powershell
git add -- apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/transfer/receive.rs apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer/queue.rs
git add -- apps/desktop/tests/discovery-sync.mjs README.md docs/init_design.md docs/data-transfer/README.md docs/device-discovery/README.md
git diff --cached --check
git commit -m "feat: 登记待确认文件请求并按原序号答复"
```

### Task 4: 队首确认框、接收状态与真实收件验收

**Files:**
- Create: `apps/desktop/src/receive-dialog.tsx`
- Modify: `apps/desktop/src/transfer.ts`、`apps/desktop/src/main.tsx`、`apps/desktop/src/device-list.tsx`、`apps/desktop/src/index.css`、`docs/data-transfer/README.md`
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/discovery-sync.mjs`、`crates/core/src/discovery/loopback_tests.rs`、`crates/core/src/discovery/loopback_tests/transfer_process.rs`

**Interfaces:**
- Consumes: Task 3 的 `pending` 和 `transfer_respond`，T02 的 `useTransfers(): TransferSnapshot | undefined`、`latestByPeer(records: readonly TransferRecord[]): Map<string, TransferRecord>`、`transferStatus(record: TransferRecord): string | undefined`、`withDiscoveryFixture(peerExe, verify, options)`。
- Produces: `respondToTransfer(transferId: string, indices: number[]): Promise<void>`、`pendingReceives(records: readonly TransferRecord[]): PendingReceive[]`、`secondsLeft(expiresAt: number, now: number): number`、`ReceiveDialog({records}: {records: readonly TransferRecord[]}): React.JSX.Element | null`、`node $sync $peer --receive`。

- [ ] **Step 1: 写页面测试。** `receiveQueue` 使用原 `snapshot(1, "42").records[0]` 派生 `a`、`b`，均为 `receive/waiting` 且有 `pending`，时间戳相同，ID 分别为 `a`、`b`。`out` 为 `send/waiting`。`respondUsesIndices` 沿用 `pickOnlyUsesDeviceId` 的 invoke 替身。`receiveLabels` 中 `label(state)` 调用 `transferStatus({...a, state})`。

```js
assert.deepEqual(pendingReceives([out, a, b]), [a, b]);
assert.deepEqual(pendingReceives([{...a, pending:undefined}, b]), [b]);
assert.deepEqual([6000, 59999, 60001].map(t => secondsLeft(60000,t)), [54,1,0]);
await respondToTransfer("a", [7,2]);
await respondToTransfer("b", []);
assert.deepEqual(calls, [["transfer_respond",{transferId:"a",indices:[7,2]}],
                         ["transfer_respond",{transferId:"b",indices:[]}]]);
assert.equal(label({kind:"waiting"}), "请求发送");
assert.equal(label({kind:"receiving"}), "↓ 42%");
assert.equal(transferStatus({...a, transferredBytes:"100",state:{kind:"receiving"}}), "↓ 100%");
assert.equal(label({kind:"completed"}), "已接收");
assert.equal(label({kind:"rejected",reason:"declined"}), "已拒绝");
assert.equal(label({kind:"rejected",reason:"timeout"}), "已超时");
for (const [reason,text] of Object.entries({decisionTimeout:"已超时",storage:"保存失败",
  peerStorage:"对方读取文件失败",io:"连接中断",protocol:"连接中断"}))
  assert.equal(label({kind:"failed",reason}), text);
for (const [by,reason,text] of [["local","user","已取消"],["peer","user","对方已取消"],["peer","shutdown","对方已退出"]])
  assert.equal(label({kind:"cancelled",by,reason}), text);
```

- [ ] **Step 2: 扩展独立发送对端。** `peer_child` 增加 `OFFER_FILES`、`OFFER_PAIR`，调用 `transfer_process::offer_files(identity: &DeviceIdentity, discovery: &DiscoveryService, pair: bool) -> ()`。复用 `offer_declined` 的真实候选、回环服务、`sample()` 和 `send_candidates`。首种发下表三项。第二种在同一运行时连续发两笔，首文件分别为 `甲.bin`、`乙.bin`，各附 `空.txt`，两笔都发出再等结果。按 ID 收集状态，允许进度穿插。仅新场景用 `rt.block_on` 内的 `tokio::time::timeout(Duration::from_secs(85), ...)`，避免原 `run_transfer` 的 20 秒截断等待。关闭服务后输出 `DISCOVERY_TEST FILE_RESULTS <JSON>`，按 ID 映射 `completed/declined/timeout`，其余终态报错。保留 `GO/OFFER` 和 T02 `LISTEN` 全流程。

| 原名 | 源字节 | 预期保存名 |
| --- | --- | --- |
| `样本.bin` | `sample()` 的 65_539 字节 | `样本 (2).bin` |
| `CON.txt` | 空 | `_CON.txt` |
| `图<片>?*.txt. `（末尾一个空格） | `[0,255,1]` | `图_片___.txt` |

- [ ] **Step 3: 写 `--receive` 真实接收用例。** 在 `discovery-sync.mjs` 从 `node:fs/promises` 引入 `readdir`，给参数、帮助和 `main` 加模式，调用 `withDiscoveryFixture(peerExe, assertReceive, {receive:true})`。启动前在 `profile` 下建 `downloads`，仅给 A 传 `LOCAL_FIRST_DOWNLOAD_DIR` 并将目录交给 `verify`。其他场景清除继承值，保留 T02 的 `pick`、身份与清理。预写 `样本.bin`、`样本 (1).bin` 为 `old0`、`old1`。`assertReceive(fixture)` 安装现有探针，`GO` 后等双方互见，发 `OFFER_FILES`。用 `until` 等真实 `dialog[open]` 与 `.row-status`，按按钮文本点击「接收」，再等状态变为「已接收」。按下列时点断言，`b` 是 B 的公告，`first` 是该笔记录。

```js
assert.equal(title, "Windows · " + b.deviceId.slice(0,4) + " 想发送 3 个文件");
assert.deepEqual(names, ["样本.bin","CON.txt","图<片>?*.txt. "]);
assert.deepEqual(sizes, ["64.0 KiB", "0 B", "3 B"]);
assert.equal(locationText, "保存到「下载」");
assert.equal(waitingStatus, "请求发送");
assert.deepEqual(JSON.parse(await peer.waitFor("FILE_RESULTS", 22_000)), {[first.transferId]:"completed"});
assert.equal(doneStatus, "已接收");
const expected = new Map([["样本.bin",Buffer.from("old0")],["样本 (1).bin",Buffer.from("old1")],
  ["样本 (2).bin",Buffer.from(Array.from({length:65539},(_,i)=>i%251))],
  ["_CON.txt",Buffer.alloc(0)],["图_片___.txt",Buffer.from([0,255,1])]]);
assert.deepEqual((await readdir(downloads)).sort(), [...expected.keys()].sort());
for (const [name,bytes] of expected) assert.deepEqual(await readFile(join(downloads,name)),bytes);
```

- [ ] **Step 4: 写拒绝、排队和真实超时用例。** 继续发送 `OFFER_PAIR`。从快照的实际登记顺序取 `[head, next]`，核对只有一框、标题等待数和首文件。通过 `reload` 刷新，等到第二笔到达至少 6 秒后点击第一笔「拒绝」。检查第二笔原截止点，保持不操作直至 Core 超时。Node 用 `until(..., "timeout", 75_000)` 多次短读 DOM，避免单次 CDP 命令超过 5 秒。最后再刷新，验证不重播旧提示。

```js
assert.deepEqual([dialogCount, queueHint, restoredName], [1,"另有 1 个请求等待",head.firstFileName]);
assert.equal(nextName, next.firstFileName);
assert.equal(restoredDeadline, next.pending.expiresAt);
assert.ok(remaining <= 54 && remaining > 0);
assert.deepEqual([dialogAfter, toast, finalStatus], [0,"已超时，自动拒绝","已超时"]);
assert.ok(elapsedMs >= 59_000 && elapsedMs < 65_000); // 从 next.startedAt 到观测终态
assert.deepEqual(JSON.parse(await peer.waitFor("FILE_RESULTS", 90_000)),
  {[head.transferId]:"declined",[next.transferId]:"timeout"});
assert.equal(toastAfterReload, undefined);
assert.deepEqual((await readdir(downloads)).sort(), [...expected.keys()].sort());
```

- [ ] **Step 5: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 应缺接收导出。重建夹具，在外部 Vite 运行时 `node $sync $peer --receive` 等不到确认框。
- [ ] **Step 6: 扩展 `transfer.ts`。** 给现有 `TransferRecord` 加 Task 3 可选字段，定义 `PendingReceive = TransferRecord & { pending: NonNullable<TransferRecord["pending"]> }`。按登记顺序筛选 `receive + waiting + pending`。用 `Math.max(0, Math.ceil((expiresAt - now) / 1000))` 计算秒数。`respondToTransfer` 仅传 `{transferId, indices}`。在 `transferStatus` 同一函数按 Step 1 扩展接收分支，复用大整数百分比和取消映射，保留 `latestByPeer` 和 `.row-status`。
- [ ] **Step 7: 实现确认框。** `main.tsx` 把现有 `useTransfers` 的同一份记录交给 `DeviceList` 和 `ReceiveDialog`。从 `device-list.tsx` 导出 `PinMarker({platform}: {platform: Platform})`。用原生 `dialog.showModal()` 和 `aria-labelledby` 展示队首，阻止 Esc 隐式关闭及底层清选，卸载关闭。标题、等待数、总大小、逐行原名与大小、保存位置和「54 秒后自动拒绝」按原型，原名用 React 文本。`formatSize(bytes: string): string` 用整数显示 B，达到 1024 时按 1024 进位到 KiB、MiB 等并保留一位小数。`index.css` 设置居中、明暗遮罩、宽度最多 380px、列表最高 168px 可滚动，小窗不截断按钮。
- [ ] **Step 8: 绑定决定和倒计时。** 两按钮仅提交 `[]` 或 `pending.files.map(f => f.index)`。按 ID 防重入，准备期间禁用，仅准备文件出错向当前请求显示「保存失败」并恢复操作。失效时等待快照，不能把超时报成保存失败。定时器按 `Date.now()` 重算，切换和卸载清理，归零仅禁用按钮，不代发拒绝。以新快照推进队列，只在本次观察到接收等待转 `rejected/timeout` 时显示「已超时，自动拒绝」，初读历史记录不提示。迟到的命令结果不能影响新队首。
- [ ] **Step 9: 验绿与工作区检查。** 依次退出 0，Core 依赖过滤无输出。

```powershell
node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs
pnpm build
pnpm format:check
pnpm lint
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all | Select-String 'tauri'
```

- [ ] **Step 10: 复验 Debug。** 重建夹具，保持外部 Vite。依次应看到 `T03 desktop receive`、`T02 desktop send`、`T01 desktop transfer`、`T04 WebView2 discovery sync`、`T05 WebView2 discovery retry`、`T06 WebView2 discovery recovery`、`T07 Windows offline lifecycle` 的 `passed`。`--receive` 在全部断言及夹具清理完成后才打印成功。

```powershell
node $sync $peer --receive
node $sync $peer --send
node $sync $peer --transfer
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 11: 复验开发与 Release 生命周期。** 在另一终端按 Ctrl+C 关闭自己启动的外部 Vite。保留 `LOCAL_FIRST_TEST_DEV_PORT`，清除 Debug 覆盖。预期 `T07 Windows offline lifecycle passed (dev)`、Release 构建退出 0、`T07 Windows offline lifecycle passed (release)`，Release 无 Vite。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
```

- [ ] **Step 12: 复核 Windows 界面。** 在两个 PowerShell 终端各执行下列两行，使用同一空闲 UDP 端口和各自的新身份。A 另设 `$env:LOCAL_FIRST_DOWNLOAD_DIR = Join-Path $env:LOCAL_FIRST_IDENTITY_DIR 'files'` 后运行 `.\target\release\local-first.exe`。在保留 `$peer` 的 B 终端运行 `& $peer --exact discovery::loopback_tests::peer_child --ignored --nocapture`，输入 `GO`，等 `FOUND`，保持 B 在前台并输入 `OFFER_FILES`。预期 A 任务栏闪烁且不抢焦点。切回 A 核对图标、遮罩、焦点、原名及按钮，分别用明暗主题和 320×400、800×540 复测。每笔答复后等 `FILE_RESULTS`，最后输入 `STOP`，关闭 A。未观察的项注明未验证。

```powershell
$env:LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT = '45703'
$env:LOCAL_FIRST_IDENTITY_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
```
- [ ] **Step 13: 更新传输 README。** 写入接收步骤、`--receive` 用法及实测边界，区分 Debug 实收、开发及 Release 生命周期、手验与未测平台。说明写满磁盘报保存失败并清理未完成项，崩溃可能残留 `.lfpart`，不添加来源标记。保留 T02 发送能力，清掉「同版本仍拒绝」等失效描述。协议、总清单与 T11 的导航不动。
- [ ] **Step 14: 提交交互、双端验收和结果。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/receive-dialog.tsx apps/desktop/src/main.tsx apps/desktop/src/device-list.tsx apps/desktop/src/index.css
git add -- apps/desktop/tests/transfer.test.mjs apps/desktop/tests/discovery-sync.mjs crates/core/src/discovery/loopback_tests.rs crates/core/src/discovery/loopback_tests/transfer_process.rs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 逐笔确认接收并验证下载目录文件与超时"
```
