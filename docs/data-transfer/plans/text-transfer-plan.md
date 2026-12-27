# 桌面端文本收发实施计划

> 给执行者　用复选框跟踪进度。按仓库约定，仅在用户指定时使用 Superpowers。若选择分任务独立执行与审阅，使用 `superpowers:subagent-driven-development`，若选择在当前会话顺序执行，使用 `superpowers:executing-plans`。

**目标**　两台在线电脑之间可直发剪贴板文本或编辑后发送，接收方确认后可复制或查看，应用在操作结束后释放正文。

**架构**　沿用 Core 的 `ItemKind::Text`、加密连接、逐笔确认与回执。桌面 Rust 持有发送源、接收缓冲和系统剪贴板操作，React 持有当前草稿和正在查看的正文。传输队列只处理状态和一次性结果，不等待用户、正文或剪贴板。

**技术栈**　Rust、Tokio、Tauri 2、React 19、TypeScript、i18next、Phosphor、Node 内置测试和现有 Windows 双实例验收脚本。

**依据**　[已确认的设计](../specs/text-transfer-design.md) · [离线交互原型](../specs/text-transfer-prototype.html) · [现有传输实现](../README.md) · [协议](../protocol.md) · [Windows 验收](../../init_design.md#windows-验收)。基线为 `3e2aa8c`，下列步骤均待执行。

## 全局约束

- 一笔仅含一段 **1 至 1,048,576 个 UTF-8 字节**的纯文本。保留空白和换行，按实际提交的字符串计数。文件仍可多选、部分接收。空清单、多段文本、混发整笔拒绝。
- 触发时锁定完整设备 ID，提交前重新查询地址。仅主动操作读写剪贴板，不监听、不自动同步、不自动打开内容。只读系统提供的纯文本，包括显式提供的路径文本。
- 确认前只发清单。接收倒计时从到达起算 60 秒，排队不重置。沿用 Core 的发送侧等待期限、取消和旧端拒绝语义，不改协议、端口或 Core 依赖。
- 正文只随预填、编辑发送、查看、失败回退或手动复制的单次命令跨 IPC。快照、进度、历史、日志、错误、磁盘与浏览器存储均无正文。终态文本不能重发或定位，不清空系统剪贴板。
- 沿用主窗口标题栏、文件拖放和中英文资源。界面以原型为准，窗口覆盖 800 × 540、320 × 400，图标有可访问名称及悬停、键盘聚焦提示。

## 优先审查的五个场景

| 容易遗漏的情况 | 必须保持的行为 | 对应测试 |
| --- | --- | --- |
| 两台设备同名，读剪贴板期间切换选中项或原设备下线 | 原目标收件或提示离线，不能改发 | T2、T7 的 `lockedTarget` |
| 上一次打开编辑框的读取结果迟到，或用户已经输入又删空 | 不覆盖新草稿、不再次预填 | T7 的 `latePrefill` |
| 第 65,536 字节落在表情中间，或尾字节非法 | 完整收齐再解码，坏数据没有成功回执 | T4、T6 的 `split_utf8`、`invalid_no_receipt` |
| 写入端已关闭，完成事件尚未到达就取消、断线或退出 | 丢弃缓冲，结束等待，不复制、不展示 | T6 的 `terminal_wins` |
| 待确认行先消失，随后到达第二笔或页面重载 | 本笔按原决定仅处理一次，不串笔、不重放 | T5、T9 的 `receiptOnce` |

## 文件与执行顺序

以下简写均相对仓库根目录。任务中的文件清单同时限定该次提交的范围。每步先跑指定用例，确认失败原因吻合，再实现、复测，按列出的提交说明单独提交本任务改动。

| 位置 | 职责 |
| --- | --- |
| `R/` = `apps/desktop/src-tauri/src/` | `transfer.rs` 与 `main.rs` 暴露命令。`transfer/` 下改造记录、发送、收件和队列，新增 `text.rs`、`clipboard.rs` |
| `U/` = `apps/desktop/src/` | `transfer.ts` 维护 IPC 与记录联合类型。新增 `text-flow.ts`、`text-dialog.tsx`、`text-dialog.css`、`action-icon.tsx`。设备页、文件确认框、面板和菜单沿用现有组件 |
| `T/` = `apps/desktop/tests/` | 在现有测试旁新增 `text-flow.test.mjs` 和 `text-transfer.mjs`。Rust 测试放在所属模块 |
| 仓库根目录 | `Cargo.lock` 随桌面依赖更新。功能接通后同步已有正式文档，保留过程文档与产品说明的边界 |

按 T1 至 T9 顺序实施。T1–T4 可用单元测试验证。T5 先用模拟请求验证界面，T6 再允许真实文本请求进入确认队列。T7–T8 接入发送入口，T9 做双实例与跨平台验收。

所有命令在根目录运行。初次安装用 `pnpm install --frozen-lockfile`。基线已运行 `cargo test --locked -p local-first --bin local-first transfer::` 和 `node --test "apps/desktop/tests/*.test.mjs"`，分别通过 48 和 37 项。后文同名命令需在改动后重跑。

---

### T1　区分文件和文本记录，限制可用操作

**修改**　`R/transfer/{records,queue,receive}.rs`，`U/{transfer.ts,transfer-panel.tsx,receive-dialog.tsx}`，`U/i18n/locales/{zh-CN,en}.ts`。

**测试**　上述 Rust 模块，`T/{transfer,device-menu,i18n}.test.mjs`、`T/{device-menu,transfer-progress,transfer-panel}.mjs` 中的文件记录样例。

**接口**　`TransferRecord` 的顶层 `kind` 标明内容，独立于 `state.kind`。Rust 用 `#[serde(flatten)] content: TransferContent`，枚举按 `kind` 标记，变体与字段使用 camelCase。TS 的 `TransferRecord = FileRecord | TextRecord` 共用设备、方向、时间、状态和十进制字符串字节数。

- [ ] **1. 固定记录与动作契约。** 在 `queue.rs` 用 `sample_record` 生成收发记录，在 `transfer.test.mjs` 使用同一设备的失败文件 `f`、失败文本 `t` 和已接收文本 `r`。

```rust
// text_record_shape，j 为待确认文本记录序列化的结果
assert_eq!(j["kind"], "text");
assert_eq!(j["pending"], json!({"expiresAt": 61000}));
assert!(["fileCount", "firstFileName", "acceptedCount", "text"].iter().all(|k| j.get(*k).is_none()));
```

```js
// textActions，三笔记录均使用 snapshot() 中的同一 peer
assert.deepEqual(retryIdsByPeer([f, t]).get(f.peer.deviceId), [f.transferId])
assert.equal(canReveal(r), false)
assert.equal(transferStatus(r), "已接收")
assert.equal(canCancel({ ...r, state: { kind: "receiving" } }), true)
```

- [ ] **2. 验证失败。** 运行 `cargo test --locked -p local-first --bin local-first text_record_shape` 和 `node --test apps/desktop/tests/transfer.test.mjs`。旧记录缺少内容判别字段，文本会被当作可重发或可定位的文件。
- [ ] **3. 改造序列化与更新。** `TransferContent::Files { file_count: u32, first_file_name: String, accepted_count: Option<u32> }` 保留旧字段，`Text` 无附加字段。`PendingOffer.files` 改为可省略的 `Option<Vec<OfferedFile>>`。`TransferSnapshot::apply`、`Job::Finish` 仅对文件更新数量和名称。`can_retry`、`reveal_path` 都要检查文件类型。此时仍沿用现有纯文件入站筛选。
- [ ] **4. 更新消费方。** `FileRecord.pending` 保留 `{ files, expiresAt }`，`TextRecord.pending` 仅有 `{ expiresAt }`。`pendingReceives` 返回收窄为有 `pending` 的联合，文件确认框只消费 `kind === "files"`。修正 `canRetry`、`canReveal`、`transferStatus` 和面板标题。文本显示「纯文本」，`storage`、`peerStorage`、`invalid` 不出现文件措辞。保持 `retryIdsByPeer`、进度聚合和移除逻辑共用。仅给文件记录样例加 `kind: "files"`，不要改拖放事件。
- [ ] **5. 复测。** 两条基线命令及 `pnpm build` 通过。覆盖部分接收、超大文件字节数、已完成文本无定位、失败文本无重发、从同设备重发只取文件。
- [ ] **6. 提交**　`refactor: 区分文件与文本传输记录及可用操作`

### T2　发送内存中的纯文本

**修改与测试**　`R/transfer.rs`、`R/transfer/{send,queue}.rs`、`R/main.rs`、`U/transfer.ts`、`U/i18n/locales/{zh-CN,en}.ts`、`T/transfer.test.mjs`。

**接口**　`send::prepare_text(text: String, lookup: impl FnOnce() -> (Option<DeviceInfo>, Vec<SocketAddrV4>)) -> Result<Batch, TransferError>`。`TransferRuntime::send_text(&self, discovery: &DiscoveryState, device_id: &str, text: String)` 异步返回 `Result<Uuid, TransferError>`。`sendText(deviceId: string, text: string): Promise<string>` 调用 `transfer_send_text({ deviceId, text })`。

- [ ] **1. 写边界与目标测试。** `send.rs` 用现有 `peer()` 和 `addr()` 构造测试数据。`text_source` 通过 `AsyncReadExt::read_to_end` 读回一条含制表符、中文、表情和末尾换行的样本。`lockedTarget` 用 TS 现有的 `window.__TAURI_INTERNALS__.invoke` 替身断言命令参数。

```rust
// text_source
let online = || (Some(peer()), vec![addr()]);
let mut batch = prepare_text("\t甲🙂\n".into(), online).unwrap();
assert_eq!(batch.items.len(), 1);
assert!(matches!(&batch.items[0].kind, ItemKind::Text));
let mut bytes = Vec::new();
batch.items[0].source.read_to_end(&mut bytes).await.unwrap();
assert_eq!(prepare_text(" ".repeat(1_048_576), online).unwrap().items[0].size, 1_048_576);
assert!(matches!(prepare_text(String::new(), online), Err(TransferError::EmptyText)));
assert!(matches!(prepare_text("a".repeat(1_048_577), online), Err(TransferError::TextTooLarge)));
assert!(matches!(prepare_text("甲".into(), || (None, vec![])), Err(TransferError::PeerOffline)));
assert_eq!(bytes, "\t甲🙂\n".as_bytes());
```

- [ ] **2. 验证失败。** `cargo test --locked -p local-first --bin local-first text_source` 和 `node --test --test-name-pattern=lockedTarget apps/desktop/tests/transfer.test.mjs` 应暴露尚未定义的发送接口。
- [ ] **3. 准备数据源。** 在 `send.rs` 新增 `MAX_TEXT_BYTES: usize = 1_048_576`、`validate_text(text: &str) -> Result<(), TransferError>`，复用到 T3。校验后按原 ID 调用 `transfer_target`，空地址同样返回 `PeerOffline`。用 `Cursor::new(text.into_bytes())` 交给唯一的 `OutgoingItem`，`size` 为原字节数，`kind` 为 `ItemKind::Text`。修正 `enqueue`，文本的启动错误不得映射为 `TooManyFiles`。
- [ ] **4. 复用入队通道。** 从 `start_paths` 提取 `async fn start_batch(jobs: &mpsc::UnboundedSender<Job>, batch: Batch, paths: Option<Vec<PathBuf>>, replaces: Option<Uuid>) -> Result<Uuid, TransferError>`。`Job::Start` 的文件路径随之改为可选，文件传 `Some(paths)`，文本两个选项均为 `None`。提交前从条目提取元数据，成功后只登记文件路径。保留原有重发替换校验，文本不能替换旧记录。注册命令与 TS 包装，新增 `emptyText`、`textTooLarge` 双语错误。
- [ ] **5. 复测。** 两条基线命令及 `pnpm build` 通过。扩展 `early_events` 确认文本发送事件早到也只建一行，`retry_source` 返回 `RetryDenied`，失败入队无记录，接收方拒绝后不再持有发送源。
- [ ] **6. 提交**　`feat: 通过现有传输队列发送纯文本`

### T3　接入剪贴板，保留复制失败时的正文

**新增**　`R/transfer/clipboard.rs`。**修改与测试**　`apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock`、`R/{main,transfer}.rs`、`U/transfer.ts`、`U/i18n/locales/{zh-CN,en}.ts`、`T/transfer.test.mjs`。

**接口**　`readClipboard(): Promise<string>` → `transfer_read_clipboard()`，`sendClipboard(deviceId: string): Promise<string>` → `transfer_send_clipboard({ deviceId })`，`copyText(text: string): Promise<void>` → `transfer_copy_text({ text })`。Rust 依次返回 `Result<String, TransferError>`、`Result<Uuid, TransferError>`、`Result<(), TransferError>`。

- [ ] **1. 在新模块写测试。** 以闭包代替系统写入，计数并让写入失败。`clipboard_read_errors` 覆盖空串、无文本格式、被占用、恰好上限和超限。`clipboardCalls` 记录调用名和参数，断言直发只调用一次且参数仅为 `{ deviceId }`。

```rust
// clipboard_read_errors，read_error 接收插件错误
assert_eq!(read_error(arboard::Error::ContentNotAvailable.into()), TransferError::NoClipboardText);
assert_eq!(read_error(arboard::Error::ClipboardOccupied.into()), TransferError::ClipboardReadFailed);
// clipboard_fallback
let result = deliver(TextAction::Copy, "甲\n".into(), |_| Err(TransferError::ClipboardWriteFailed));
assert_eq!(json!(result), json!({"kind":"view","text":"甲\n","copyFailed":true}));
assert_eq!(json!(deliver(TextAction::Copy, "乙".into(), |_| Ok(()))), json!({"kind":"copied"}));
assert_eq!(json!(deliver(TextAction::View, "丙".into(), |_| panic!())), json!({"kind":"view","text":"丙","copyFailed":false}));
```

- [ ] **2. 验证失败。** 在 `transfer.rs` 声明 `mod clipboard` 后，运行 `cargo test --locked -p local-first --bin local-first clipboard` 和 `node --test --test-name-pattern=clipboardCalls apps/desktop/tests/transfer.test.mjs`，应缺少交付函数和 IPC 包装。
- [ ] **3. 配置桌面依赖。** 只给桌面 crate 添加 `tauri-plugin-clipboard-manager = "2"`，在 `main.rs` 注册插件，不授予 WebView 插件权限。插件把[底层错误](https://github.com/tauri-apps/plugins-workspace/blob/v2/plugins/clipboard-manager/src/error.rs)归入 `Clipboard(String)`。为区分无格式和读取失败，在桌面直接引用插件已用的 `arboard = { version = "3.6", default-features = false }`，仅用于构造错误对照值。执行 `cargo check -p local-first` 更新锁文件，用 `cargo tree --locked -p local-first -i arboard` 确认共用一个版本。
- [ ] **4. 实现读取。** `async fn read(app: tauri::AppHandle) -> Result<String, TransferError>` 在 `spawn_blocking` 内借助 [ClipboardExt](https://docs.rs/tauri-plugin-clipboard-manager/latest/tauri_plugin_clipboard_manager/struct.Clipboard.html#method.read_text) 调用一次 `read_text()`。空串直接返回 `noClipboardText`。`fn read_error(error: tauri_plugin_clipboard_manager::Error) -> TransferError` 将 `Clipboard` 内字符串与 `arboard::Error::ContentNotAvailable` 经插件 `From` 转换后的内容精确比对。相同则返回 `noClipboardText`，其余返回 `clipboardReadFailed`。不解析英文片段、不回传底层消息。调用 T2 校验，预填返回文字，直发直接调 `send_text`。
- [ ] **5. 实现交付。** 定义 `TextAction::{Copy, View}` 和 `TextResult::{Copied, View { text: String, copy_failed: bool }}`，按上述 JSON 序列化。`fn deliver(action: TextAction, text: String, write: impl FnOnce(&str) -> Result<(), TransferError>) -> TextResult` 仅在复制时尝试写一次。`async fn deliver_text(app: tauri::AppHandle, action: TextAction, text: String) -> TextResult` 在工作线程执行写入，保留原文直到写入确认，线程异常也回退查看。手动复制复核长度，失败只返回 `clipboardWriteFailed`。注册三个命令，补 TS 包装与双语错误。
- [ ] **6. 复测。** 重跑第 2 步及 `pnpm build`。断言预填和直发读同一纯文本格式，混合 HTML、纯文本路径按纯文本处理，只有文件列表或图片时无发送记录。真实系统格式留到 T9 验证。
- [ ] **7. 提交**　`feat: 支持剪贴板预填、直发与复制失败回退`

### T4　收齐并校验文本后才允许回执

**新增与测试**　`R/transfer/text.rs`。**修改**　`R/transfer.rs` 声明模块及 `InvalidText`、`TextInterrupted` 错误。

**接口**　`type TextBody = oneshot::Receiver<Result<String, TransferError>>`。`text::target(items: &[Item]) -> Result<(IncomingItem, TextBody), TransferError>` 只接受一项非空 `ItemKind::Text`，复用 T2 字节上限，使用清单的真实 `index`。

- [ ] **1. 写 `split_utf8` 和 `invalid_utf8` 测试。** 测试辅助函数 `item(index: u32, size: u64) -> Item` 构造文本项。另测超写、少写、半途丢弃、重复关闭和无效清单。

```rust
let s = "a".repeat(65_535) + "🙂";
let (mut input, mut body) = target(&[item(7, 65_539)]).unwrap();
assert_eq!(input.index, 7);
input.sink.write_all(&s.as_bytes()[..65_536]).await.unwrap();
assert!(matches!(body.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
input.sink.write_all(&s.as_bytes()[65_536..]).await.unwrap();
input.sink.shutdown().await.unwrap();
assert_eq!(body.await.unwrap().unwrap(), s);
// invalid_utf8
let (mut bad, bad_body) = target(&[item(7, 1)]).unwrap();
bad.sink.write_all(&[0xff]).await.unwrap();
assert!(bad.sink.shutdown().await.is_err());
assert_eq!(bad_body.await.unwrap(), Err(TransferError::InvalidText));
```

- [ ] **2. 验证失败。** `cargo test --locked -p local-first --bin local-first transfer::text::` 应因 `target` 尚未定义而失败。
- [ ] **3. 实现 `TextSink: AsyncWrite`。** 校验长度后按声明大小分配一个 `Vec<u8>`，阻止超写。`flush` 不交付。首次 `poll_shutdown` 校验长度，用 `String::from_utf8` 接管缓冲，移动结果到一次性通道。非法编码仅发送错误码并返回 `io::ErrorKind::InvalidData`，丢弃原始字节。正常重复关闭幂等。丢弃未完成写入端会关闭通道。
- [ ] **4. 复测。** 重跑第 2 步，检查正文只在关闭后可取一次，非法数据使 [Core 的写入结束步骤](../../../crates/core/src/transfer/item.rs)失败。此处只生成内部结果，交给页面仍须等 T6 的 `Completed`。
- [ ] **5. 提交**　`feat: 校验内存接收长度与完整 UTF-8 文本`

### T5　接收确认、查看和单次复制

**新增**　`U/{text-flow.ts,text-dialog.tsx,text-dialog.css,action-icon.tsx}`、`T/text-flow.test.mjs`。**修改与测试**　`U/{receive-dialog.tsx,transfer.ts}`、`U/i18n/locales/{zh-CN,en}.ts`、`T/{transfer,i18n}.test.mjs`。

**接口**　`TextAction = "copy" | "view"`，`TextResult = { kind: "copied" } | { kind: "view", text: string, copyFailed: boolean }`。`acceptText(transferId: string, action: TextAction): Promise<TextResult>` 调用 `transfer_accept_text({ transferId, action })`。`Receipt = { token: number, record: TextRecord } & ({ phase: "receiving" } | { phase: "view", text: string, copyFailed: boolean })`，空闲为 `undefined`。

- [ ] **1. 写 `receiptOnce` 测试。** 构造令牌为 1 的接收状态 `a`、令牌为 2 的下一笔 `b`，以及 `copyFailed: true` 的查看结果 `fallback`。另测 `pendingReceives` 返回文件、文本交错的原到达顺序，`secondsLeft(61_000, 60_999) === 1`。

```js
assert.equal(settleReceipt(b, 1, fallback), b)
assert.equal(settleReceipt(a, 1, { kind: "copied" }), undefined)
const reading = settleReceipt(a, 1, fallback)
assert.equal(reading.text, fallback.text)
assert.equal(settleReceipt(reading, 1, { kind: "copied" }), reading)
assert.equal(settleReceipt(undefined, 1, fallback), undefined)
```

- [ ] **2. 验证失败。** `node --test apps/desktop/tests/text-flow.test.mjs` 应提示缺少 `settleReceipt` 或对应模块。
- [ ] **3. 保持操作存活。** 在 `text-flow.ts` 实现 `settleReceipt(current: Receipt | undefined, token: number, result: TextResult): Receipt | undefined`。`ReceiveDialog` 持有当前操作，置于以 `head.transferId` 为键的子组件之外。点击先以 ref 锁定 ID 与令牌，再调用一次命令。仅匹配的结果能更新状态。`pending` 消失、StrictMode 重挂载或完成快照不得触发接收、复制。拒绝复用 `respondToTransfer(id, [])`，文件继续使用原确认框。
- [ ] **4. 实现确认与接收中。** `TextOffer` 显示来源、倒计时、排队数、纯文本和大小。焦点先落在非操作区域，遮罩、`Esc` 和初始回车均不答复。Windows 按 `Copy / Eye / 拒绝` 排列，macOS 反向。橙色复制与查看都只有图标，提示「接收并复制」「接收并查看」。决定后防双击，接收中显示取消入口，`canCancel` 为真时才允许调用 `cancelTransfer`。取消竞态服从最终状态，命令失败清理本次操作并继续队列。补齐 `invalidText`、`textInterrupted` 双语文案，取消或过期优先显示对应终态。
- [ ] **5. 实现查看与复制。** `TextViewer` 以纯文本节点展示「收到的文本」、来源、大小和可滚动、折行、可选择的正文。复制失败展示「复制失败，可重试或手动选择文字」。右上仅放「复制全文」图标，失败时提示「重试复制全文」。手动复制成功短暂显示对勾并播报，保持窗口打开。底部保留「关闭后不保留正文」和唯一「关闭」。`Esc` 或 macOS `⌘+.` 也能关闭。关闭清空正文，迟到的复制结果不能操作下一笔。
- [ ] **6. 处理队列与提示。** `ActionIcon` 接收 `label: string`、`tip: string`、图标子元素及原生按钮属性，32 × 32，悬停或聚焦显示单个提示，弹窗内提示随弹窗渲染。直接复制成功仅播报「已接收并复制到剪贴板」。查看时仅更新排队数和最近过期时间，不抢焦点。排除当前 ID。若命令返回时待确认行仍在，屏蔽已答复 ID，直至新快照移除该行，不能二次弹出。沿用 250 ms 本地倒计时，过期、撤回后跳过失效行，关闭后显示下一笔。
- [ ] **7. 复测。** `node --test "apps/desktop/tests/*.test.mjs"` 和 `pnpm build` 通过，确认中英文键、插值及复数一致。按钮顺序、单焦点和真实命令由 T9 验证。
- [ ] **8. 提交**　`feat: 支持文本确认、只读查看与手动复制`

### T6　接通真实收件，按终态交付一次

**修改与测试**　`R/transfer/{records,receive,queue}.rs`、`R/{transfer,main}.rs`。使用 T4 的 `target`、T3 的 `deliver_text` 和 T5 的命令约定。

**接口**　`Inbox::accept_text(&mut self, id: Uuid, now: Instant) -> Result<TextBody, TransferError>`。新增 `Job::AcceptText(Uuid, oneshot::Sender<Result<String, TransferError>>)`。`async fn transfer_accept_text(app: tauri::AppHandle, state: State<'_, TransferRuntime>, transfer_id: Uuid, action: TextAction) -> Result<TextResult, TransferError>`。

- [ ] **1. 写收件与终态测试。** 用 `records.rs` 的 `verified_offer()` 将清单改为单项 `index = 7, size = 3, kind = Text`，在 `receive.rs` 的 `Pair` 旁新增 `async fn offer_text(&mut self, bytes: Vec<u8>) -> Incoming`，将发送端原先忽略事件的回调接入独立测试通道。沿用 `late_prepare_case` 的队列夹具，控制终态到达时机。

```rust
// text_offer，started_at = 1000
assert_eq!(j["peer"]["displayName"], "Windows · K7QD");
assert_eq!(j["totalBytes"], "3");
assert_eq!(j["pending"], json!({"expiresAt": 61000}));
// terminal_wins，result 是命令的一次性接收端
assert!(matches!(result.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
// 先写完后注入 Cancelled 或 Failed，分别断言
assert_eq!(result.await.unwrap(), Err(TransferError::TextInterrupted));
// invalid_no_receipt，发送 0xff 后断言发送端终态
assert!(matches!(sender_state, TransferState::Failed(Failure::PeerStorage)));
```

- [ ] **2. 验证失败。** `cargo test --locked -p local-first --bin local-first transfer::` 应暴露纯文本被拒绝或缺失 `AcceptText`。补上截至 `arrived + 60s`、重复答复、文件误用文本命令、文本非空 `indices` 和重复 ID 的拒绝用例。
- [ ] **3. 放行单条文本。** `TransferRecord::incoming` 仅对 `[Text]` 且大小合法的请求走新分支。与文件共用验证过的 `peer_id`、声明的平台及 `expires_at = started_at + 60_000`。`accept_text` 在消费句柄前核对 ID、类型、`preparing` 和单调截止时间，调用 `Incoming::accept(vec![item])`。错用命令不得吞掉仍可答复的请求。`transfer_respond(id, [])` 仍能拒绝两种请求。文本不经过 `download_dir`、`FirstDownload` 或保存路径表。
- [ ] **4. 处理两次完成信号。** `drive` 内用 `HashMap<Uuid, (TextBody, oneshot::Sender<Result<String, TransferError>>)>` 只登记已接受且尚未结束的请求。成功答复即清 `pending` 并发布快照。`Inbox::release` 会在 `Receiving` 时执行，不能顺带删除这张表。处理 `Job::Event` 时按以下顺序收尾。

| 事件 | 处理 |
| --- | --- |
| 等待、接收中、进度 | 沿用 `apply`，不取正文，不等待通道 |
| 首个 `Completed` | 移除本笔条目，用 `try_recv` 取已经关闭写入端的完整结果，缺失则报错。更新记录后在锁外回复命令 |
| 失败、拒绝、取消 | 移除本笔条目，保留明确的 `InvalidText` 错误，其他返回 `TextInterrupted`。即使正文已就绪也丢弃 |
| `Job::Stop`、事件通道关闭 | 结束所有等待并丢弃接收端。命令端将通道关闭转为 `TextInterrupted`，不得阻塞 `shutdown` |

- [ ] **5. 在队列外完成交付。** 注册命令，仅该命令等待一次性结果并在成功后调 `deliver_text`。页面刷新不重放已接受的命令，已决定的复制仍只执行一次，查看结果无人接收即释放。`Completed` 与写剪贴板的成败独立。
- [ ] **6. 复测。** `cargo test --locked -p local-first --bin local-first transfer::` 通过。覆盖零字节、多文本、混发、旧端拒绝、写完后取消、两笔交错、`Stop`、通道关闭、下载目录不可用和接收过程中取消。旧端用 `Incoming::reject()` 模拟，断言发送方得到 `declined`。以可控时钟测 60 秒期限，内部通道等待限 2 秒，确认所有等待任务结束，取消和文件事件可继续处理。
- [ ] **7. 提交**　`feat: 按传输终态一次性交付接收文本`

### T7　编辑、直发与收件插队

**修改与测试**　`U/{main.tsx,device-list.tsx,receive-dialog.tsx,transfer-panel.tsx,file-drag.ts,index.css}`、`U/{text-flow.ts,text-dialog.tsx,text-dialog.css}`、`U/i18n/locales/{zh-CN,en}.ts`、`T/{text-flow,file-drag}.test.mjs`、`T/discovery-sync.mjs`。

**接口**　`Draft` 保存 `token: number`、`peer: DeviceInfo`、`text: string`、`dirty: boolean`、`selection: [number, number]`。`applyPrefill(draft: Draft | undefined, token: number, text: string): Draft | undefined`，`textBytes(text: string): number`。`DeviceList` 对工具栏和 T8 菜单共用 `handleSend(deviceId: string, action: "send" | "text" | "clipboard")`。

- [ ] **1. 写 `latePrefill`、`lockedTarget`、`byteLimit` 测试。** 在 `text-flow.test.mjs` 验证预填和字节数，在 `discovery-sync.mjs` 的设备页用 `sent` 记录编辑提交的模拟参数。从空白草稿 `draft` 开始，模拟打开、输入后清空、切换同名设备、关闭重开，检查提交仍带原 ID。另测输入法组词、重复快捷键和主动取消。

```js
const dirty = { ...draft, dirty: true, text: "" }
assert.equal(applyPrefill(dirty, dirty.token, "迟到"), dirty)
assert.equal(applyPrefill(draft, draft.token - 1, "上一笔"), draft)
assert.equal(applyPrefill(undefined, draft.token, "已关闭"), undefined)
assert.equal(textBytes("甲🙂\n"), 8)
assert.equal(textBytes("🙂".repeat(262_144)), 1_048_576)
assert.deepEqual(sent, [{ deviceId: draft.peer.deviceId, text: "  \n" }])
```

- [ ] **2. 验证失败。** `node --test apps/desktop/tests/text-flow.test.mjs` 应缺少草稿处理接口。给 `discovery-sync.mjs` 的 `--send` 场景加入三按钮的图标、可访问名称、禁用态与键盘顺序断言。
- [ ] **3. 接入工具栏。** 选中设备时按 `TextT / ClipboardText / PaperPlaneTilt` 排列，文件入口保持橙色与 `.radar-header .send-button` 选择器。用 T5 的 `ActionIcon` 呈现[原型提示](../specs/text-transfer-design.md#工具栏与设备菜单)。未选在线设备均禁用。点击时捕获 `deviceId` 和显示名称，用同步锁防重复操作。直发只调用 `sendClipboard`，文件走原 `pickAndSend`。更新 `--send` 中只按一次 Tab 就到文件按钮的旧假设，并测整组按钮与错误行的间距。
- [ ] **4. 实现编辑框。** 只在点击「发送文本」的处理函数内打开草稿并调用一次 `readClipboard`。初始聚焦，读取失败、无文本或超长时允许空白输入。`applyPrefill` 同时检查令牌与 `dirty`。输入时本地 `TextEncoder` 计数，右下显示容量，空或超限禁发，超限高亮。底部仅发送和取消，不显示重新粘贴、常驻快捷键说明。Windows 发送在左，macOS 取消在左，以 `import.meta.env.IS_MACOS` 判断本机平台。
- [ ] **5. 处理提交。** `Enter` 换行，`Ctrl+Enter` 或 macOS `⌘+Enter` 发送，忽略组词和按键重复。保留普通粘贴。`Esc` 或 macOS `⌘+.` 取消，不产生记录。入队失败保留草稿，成功释放并解锁。提交期间阻止重复操作，迟到的结果按令牌处理。
- [ ] **6. 仲裁弹窗。** 在 `main.tsx` 维护编辑会话与 T5 的 `Receipt`，优先级为当前接收或查看、队首请求、编辑。收件时保存选区并暂时卸载编辑框，队列清空后恢复草稿和选区，不重读剪贴板。重叠期间仍处理原提交的成功或失败。将阻塞状态传给设备页、菜单、拖放和面板，在松开拖放时也复核。用 `file-drag.test.mjs` 模拟悬停后收件再松开，断言 `assert.equal(calls.length, 0)`。关闭时焦点归还原控件，离线时回到可用列表控件。`Esc` 不连带取消设备选择或关闭设置。
- [ ] **7. 复测。** `node --test "apps/desktop/tests/*.test.mjs"`、`pnpm build` 及 T9 环境下的 `node $runner $coreTest --send` 通过。模拟无剪贴板、断线、连续点击、取消、重开、收件覆盖草稿与切换语言，核对剪贴板调用次数。
- [ ] **8. 提交**　`feat: 在设备页编辑发送文本或直接发送剪贴板`

### T8　把两种发送动作接到设备菜单

**修改与测试**　`U/{device-menu-model.ts,device-menu.tsx,device-menu.css,device-list.tsx}`、`U/i18n/locales/{zh-CN,en}.ts`、`T/{device-menu.test,device-menu}.mjs`。

**接口**　`deviceMenuItems(deviceId: string, state: DeviceMenuState): DeviceMenuItem[]` 保留 `send`、`cancel`、`retry`，新增无 `ids` 的 `text`、`clipboard`。`runMenuAction` 按菜单目标 ID 调用 T7 的 `handleSend`。

- [ ] **1. 改造 `menuUsesAllEligibleRecords`。** 复用原样例 `b`、`state`、`busy`，混入一笔失败文本，验证方向键跳过禁用项及同名设备隔离。

```js
const items = deviceMenuItems(b, state)
assert.deepEqual(items.map(i => i.key), ["send", "text", "clipboard", "cancel", "retry"])
assert.deepEqual(items[4].ids, ["d", "f"])
assert.deepEqual(deviceMenuItems(b, busy).map(i => i.disabled), [true, true, true, true, true])
```

- [ ] **2. 验证失败。** `node --test apps/desktop/tests/device-menu.test.mjs` 应显示旧菜单仅三项。
- [ ] **3. 接入菜单。** 按「发送文件…」「发送文本…」「发送剪贴板文本」、取消、重发顺序显示。右键、`Shift+F10`、菜单键均可用。打开、聚焦和悬停均不读剪贴板。保留原有取消和重发的 ID 集合。按 `data-action` 更新旧验收中固定序号、标题提示和按钮数量的断言，覆盖 320 × 400 内的定位与边界。
- [ ] **4. 复测。** 重跑第 2 步、`pnpm build` 和 T9 环境下的 `node $runner $coreTest --menu debug-exe`。侧栏、扫描图均向正确设备发送，忙碌时不重复调用，关菜单恢复焦点，旧文件重发和拖放仍可用。
- [ ] **5. 提交**　`feat: 从设备菜单编辑发送文本或直发剪贴板`

### T9　双实例验收、文件回归与文档同步

**新增**　`T/text-transfer.mjs`。**修改**　`T/discovery-sync.mjs`。**同步**　`README.md`、`README.zh.md`、`docs/{README,init_design}.md`、`docs/{data-transfer,device-discovery}/README.md`。

**接口**　在 Windows 验收脚本的参数校验、用法提示和分派中增加 `--text debug-exe`、`--text release`，复用 `withTransferPair(variant, async () => [], verifyTextPair)`。`export async function verifyTextPair({ a, b, until })` 使用两个独立身份与下载目录。

- [ ] **1. 建立可重复的测试环境。** Windows 根目录运行 `cargo build --locked -p local-first`，在另一个终端运行 `pnpm dev`，确认 1420 端口的 Vite 就绪。下列 PowerShell 命令自动定位 Core 测试程序，T7、T8 的已有验收项也用这一入口。每次改动 Rust 后重建可执行文件。

```powershell
$coreTest = cargo test --locked -p local-first-core --lib --no-run --message-format=json |
  ForEach-Object { ConvertFrom-Json -InputObject $_ } |
  Where-Object { $_.reason -eq "compiler-artifact" -and $_.target.name -eq "local_first_core" -and $_.profile.test } |
  Select-Object -ExpandProperty executable -First 1
if (-not $coreTest -or -not (Test-Path -LiteralPath $coreTest)) { throw "未生成 Core 测试程序" }
$runner = "apps/desktop/tests/discovery-sync.mjs"
```

- [ ] **2. 写 `receiptOnce` 和 `clipboardSnapshot` 双实例断言。** 用专用测试桌面上的合成样本，两实例共用系统剪贴板。A 写入甲并点直发，确认 B 出现请求后将剪贴板改成乙。先检查 B 的确认框、快照和剪贴板，再让 B 双击复制。测试探针只记录命令名、字段名和次数，不保存真实正文。在脚本内用 `transfer_copy_text` 预置、`transfer_read_clipboard` 读回，均不计入产品调用次数。`before` 和 `after` 只采集本用例断言需要的值。

```js
assert.equal(before.clipboard, "乙")
assert.equal(before.dialog.includes("甲"), false)
assert.deepEqual(before.record.pending, { expiresAt: before.record.startedAt + 60_000 })
assert.deepEqual(directCalls, [["transfer_send_clipboard", ["deviceId"]]])
assert.equal(after.clipboard, "甲")
assert.equal(after.acceptCalls, 1)
assert.equal(after.resultKind, "copied")
assert.equal(after.viewerOpen, false)
assert.deepEqual(await readdir(b.downloads), [])
```

- [ ] **3. 验证失败再接入。** 执行 `node $runner $coreTest --text debug-exe`，旧入口应提示用法错误。接通分派，按传输 ID 等待双端终态。重跑直到通过，成功打印 `text transfer passed (debug-exe)`。调换方向后覆盖编辑、查看、复制选区和全文、关闭清理、取消、拒绝、过期及断线。
- [ ] **4. 验证竞态与内存。** 在 `verifyTextPair` 内让完成快照先于命令返回，查看期间插入第二笔，刷新页面确认没有重放。让编辑框被文件和文本收件依次打断，验证选区恢复、排队倒计时不重算。连续收发并关闭 100 条各 1 MiB 的不同测试文本，核对快照、进度事件、可达正文引用、临时目录和日志。只允许元数据随记录数增长。直发与直接复制成功的产品 IPC 均无正文，输入、倒计时、悬停无额外 IPC。释放引用后不要求工作集立即下降。
- [ ] **5. 跑文件回归。** Vite 运行时执行以下两组命令，每项应以 0 退出。保留文件多选、拖放、非连续序号部分接收、重发、进度、取消、面板定位和设备菜单的既有断言。

```powershell
foreach ($mode in "--send","--receive","--drop","--resend","--pair-flow") {
  node $runner $coreTest $mode
  if ($LASTEXITCODE -ne 0) { throw $mode }
}
foreach ($mode in "--pair","--progress","--cancel","--menu","--panel") {
  node $runner $coreTest $mode debug-exe
  if ($LASTEXITCODE -ne 0) { throw $mode }
}
```

- [ ] **6. 做质量检查及 Release 验收。** 停止上述 Vite，再按顺序执行。构建、静态检查、测试和双实例命令均应成功，Core 的依赖树不得含 Tauri 或插件。

```powershell
node --test "apps/desktop/tests/*.test.mjs"
pnpm build
pnpm format:check
pnpm lint
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
pnpm tauri build --no-bundle
foreach ($mode in "--text","--pair","--progress","--cancel","--menu","--panel") {
  node $runner $coreTest $mode release
  if ($LASTEXITCODE -ne 0) { throw $mode }
}
```

- [ ] **7. 按下表实机验收。** 每项记录系统、构建、输入、实际结果和证据位置。未实测项明确写「未验证」，不能以原型或单元测试替代。

| 环境 | 操作及通过标准 |
| --- | --- |
| Windows、macOS 各自双实例及跨系统双向 | 两端用不同身份。确认前无正文。剪贴板含网页、路径文本、纯图片、空串、纯空白、表情和末尾换行时符合设计。1 MiB 可发，多 1 字节不可发 |
| 系统剪贴板写失败、下载目录不可用 | 已完整接收则发送方仍见「已送达」。接收方自动查看并能手动重试，下载目录不可写仍能收文本，无文件落盘 |
| 队列与旧端 | 与 `3e2aa8c` 对应的旧桌面端互测时，旧端拒收文本，发送方显示「对方已拒绝」，不产生替代文件。交错请求和长时间查看不会重置原 60 秒期限 |
| Windows、macOS 的明暗主题和中英文 | 800 × 540、320 × 400 下检查图标、提示、焦点、按钮顺序、输入法和快捷键。接收时只有「拒绝」常显文字，查看仅一个关闭按钮，编辑无多余提示 |

- [ ] **8. 同步并交付。** 完成功能时更新双语首页、导航、版本规划中的当前能力、设备页操作限制及数据传输说明。说明文件与文本差异、剪贴板边界、即用即清和实际验证范围。保留协议文档中 Core 对混合清单的支持，不改版本号。运行 `git diff --check` 并核对文档链接。
- [ ] **9. 提交**　`test: 验证桌面文本互传与文件回归并同步说明`

## 完成判断

对照[设计验收表](../specs/text-transfer-design.md#验收场景)逐行核销。记录与操作看 T1，直发和编辑看 T2、T3、T7、T8，编码及回执看 T4、T6，查看、队列与清理看 T5、T6、T7，真实互传与兼容性看 T9。若有未验证平台，交付时单列其范围。
