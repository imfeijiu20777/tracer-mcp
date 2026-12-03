# tracer-app 移动端移植分析

> 目标：评估把 `tracer-app`（Tauri 2 + Vue 3 + Quasar + iroh）从 Windows 桌面端移植到 Android / iOS 时的问题与改造方案。
>
> 结论先行：**UI 与网络层基本可复用，但「文件下载」功能的产品逻辑与 PC 版不一致，需要重新设计；其次是数据路径与环境变量接入两处启动级阻塞。**

---

## 1. PC 版下载链路拆解（现状）

先把现有实现逐步拆开，后面逐环对照移动端会发生什么。

### 1.1 流程步骤

| 步骤 | 位置 | 行为 |
| --- | --- | --- |
| ① 触发 | `tracer-app/src/App.vue` `downloadFile()` | 用户点通知卡片 → DetailDialog 确认下载 |
| ② 选路径 | `App.vue` 调 `@tauri-apps/plugin-dialog` 的 `save()` | 弹出**系统保存对话框**，`defaultPath` 为原始文件名，用户选出一个**含文件名的完整文件系统路径**；取消则提示 "Download canceled" |
| ③ 建任务 | `App.vue` `createDownloadTaskId()` | 生成一次性 `task_id`，前端插入 `DownloadTask` 卡片（下载中状态） |
| ④ 调后端 | `invoke("download", { taskId, ticker, outFileName })` | `outFileName` 就是 ② 选出的完整路径 |
| ⑤ 任务校验 | `tracer-app/src-tauri/src/service.rs` `download()` | 拒绝空 id / 重复 id（`seen_download_task_ids` 一次性） |
| ⑥ 秒传检查 | `service.rs` `run_download()` | `store.has(hash)` 为真 → 跳过网络直接导出 |
| ⑦ 下载 | iroh-blobs `Downloader` 流式下载 | 进度事件 100ms 节流推送；**30s 无任何进度判定停滞失败** |
| ⑧ 导出 | `ExportOptions { mode: ExportMode::Copy, target: out_path }` | 用 **`std::fs` 语义的 Copy** 把 blob 写到用户选的路径 |
| ⑨ 事件回流 | `RecordEvent::DownloadProgress/Finished/Failed` | 前端按 `task_id` 更新进度条；完成/失败后 notify 并**立即移除任务卡片** |

### 1.2 这个模型依赖的 PC 前提

1. 存在一个用户可理解、可随意选择的**文件系统路径**；
2. 后端拿到路径后可以用 `std::fs` 直接写入；
3. App 在前台一直有网、有电、有进程，30s 停滞超时可以当作异常处理；
4. 下载完成后「文件就在那」，不需要 App 再提供后续动作。

**这四条前提在移动端全部不成立。**

---

## 2. 移动端逐环对照：下载功能会发生什么

### 2.1 `save()` 对话框：返回的不是文件路径（核心冲突）

| 平台 | 实际行为 | 后果 |
| --- | --- | --- |
| Android | 文件选择走 SAF（Storage Access Framework，`ACTION_CREATE_DOCUMENT`），返回的是 **`content://` URI**，不是文件系统路径；且 Tauri dialog 插件在 Android 端的能力集与桌面端不完全对齐，需实测 | `ExportMode::Copy` + `std::fs` **写不了 content URI**，第 ⑧ 步必然失败 |
| iOS | UIDocumentPicker 返回 security-scoped URL，访问前需要 `startAccessingSecurityScopedResource`，且受沙盒限制；Tauri 插件对 iOS save 的支持同样需要实测 | 同上，直接 fs 写入不可靠 |

> 这是 PC 与移动端**逻辑不一致的根源**：PC 是「先选目的地，再下载」；移动端系统不允许 App 自由写用户存储，心智模型变成「App 先下载到自己的地盘，再交给系统分发」。

### 2.2 导出落盘：分区存储与权限

- **Android 10+（Scoped Storage）**：App 不能随意写公共目录。写公共 `Download/` 必须走 **MediaStore API**（插一条记录，拿到 `content://` 后写入）；直接 `fs::write("/sdcard/Download/xx")` 在 Android 10+ 失败，申请 `MANAGE_EXTERNAL_STORAGE` 上架 Google Play 基本不批。
- **App 私有目录不需要权限**：`/data/data/<pkg>/files`（内部）或 `getExternalFilesDir()`（外部私有，卸载即删）都可以随意写，但**用户在文件管理器里看不到或很难找到**，下载完不给出口等于白下。
- **iOS**：只能写 App 沙盒（`Documents/`、`Library/`），写完后靠「文件 App」可见性（需 `UIFileSharingEnabled`）或分享面板（share sheet）交付给用户。

### 2.3 后台与生命周期：30s 停滞超时会误杀

- 手机锁屏 / 切后台后，系统会限制网络与 CPU：
  - **iOS**：App 进后台约 30s 内挂起，tokio 下载任务直接冻结，恢复时 QUIC 连接已死 → 必然触发停滞超时；
  - **Android**：无前台服务时进程可被回收；想正经后台下载需要前台服务（`foregroundServiceType="dataSync"`）或 WorkManager。
- 当前失败路径的代价被放大：`task_id` 一次性 + 前端完成/失败后**立即移除任务卡片**，弱网/切后台导致的失败没有任何重试入口，用户只能回到通知列表重新点一遍（虽然 iroh-blobs 层面重新下载同 hash 可复用 store 里已入库的部分数据，但 UI 上没有体现「续传」）。

### 2.4 进度事件与 UI

- 退后台后 webview 挂起，`app.emit("record-event")` 的进度事件丢失，回到前台进度条与实际状态可能脱节；需要恢复时主动 `query` 一次任务状态（目前后端没有提供任务查询命令）。
- `DownloadTaskList` 完成后立即移除卡片：PC 上文件已在用户选定目录，无妨；移动端用户需要「打开 / 分享」的落点，**完成后直接消失等于把出口也删了**。

### 2.5 存储双份占用

`FsStore`（iroh-blobs 仓库）存一份完整 blob，导出 `ExportMode::Copy` 再复制一份 → 同一文件占两份空间。桌面无所谓，手机存储紧张时是真实问题。需要决定：导出后是否清理 store 内数据，或干脆不复制、直接从 store 交付。

### 2.6 下载完成后的动作缺失

PC 的终点是「文件在文件夹里」；移动端的终点应该是「打开 / 分享 / 存到相册或下载」。这三个动作在 Tauri 生态里的现状（已查证官方文档与插件目录）：

| 动作 | 官方插件（tauri-apps 维护） | 社区插件（收录于官方插件目录 / awesome-tauri） |
| --- | --- | --- |
| 打开文件 | ❌ `tauri-plugin-opener` 在 Android/iOS **只支持 `openUrl`**，不支持 `openPath`（官方文档明确标注） | [`tauri-plugin-view`](https://github.com/ecmel/tauri-plugin-view)（View and share files on mobile）；或 [`tauri-plugin-android-fs`](https://github.com/aiueo13/tauri-plugin-android-fs) 的 `Opener` API（仅 Android） |
| 分享（share sheet） | ❌ 无官方 share 插件 | [`tauri-plugin-sharesheet`](https://github.com/buildyourwebapp/tauri-plugin-sharesheet)：Android Sharesheet / iOS Share Pane，正好覆盖该场景 |
| 保存到相册/下载 | ❌ 无官方插件 | [`tauri-plugin-android-fs`](https://github.com/aiueo13/tauri-plugin-android-fs)（仅 Android）：`PublicStorage`（公共目录）+ `MediaStore` + SAF 保存对话框 + `FileProvider` 打开；iOS 侧需自写 Swift 插件（`PHPhotoLibrary` 存相册 / `UIActivityViewController` 分享即覆盖大部分场景） |

要点：

- **`tauri-plugin-opener` 不能承担移动端的「打开文件」**：官方文档对其移动端能力标注为 "Only allows to open URLs"，`openPath` / `revealItemInDir` 仅桌面端可用。文档第 6 节风险表中的「opener 需实测」一项可以划掉——不用测了，就是不支持。
- **`tauri-plugin-android-fs`（aiueo13）是目前 Android 侧最完整的文件方案**：URI 抽象（`FsUri`）屏蔽 SAF/MediaStore 差异，默认特性不引入需要 Google Play 额外审核的权限；同时提供 JS 绑定包 `tauri-plugin-android-fs-api`。它能把方案 B（MediaStore 写 Download）和「打开文件」都覆盖掉，但**只支持 Android**，iOS 仍需少量 Swift 原生代码。
- 社区插件均需评估维护活跃度与 Tauri 版本跟进情况，锁版本使用；若担心供应链，这三个能力的原生实现（FileProvider + ACTION_SEND / UIActivityViewController / MediaStore insert）各自也就几十行 Kotlin/Swift，自写 Tauri 插件是可控的退路。

---

## 3. 移动端下载的目标方案（三选一或组合）

### 方案 A：私有目录下载 + 完成后分享/打开（推荐，改动最小）✅ 已实施

1. 前端不再调 `save()`，直接生成 `task_id` 并调用 `download`；
2. 后端把导出目标改为 `app_data_dir()/downloads/<filename>`（文件名冲突加序号）；
3. 完成后任务卡片保留，出现「打开 / 分享」按钮，通过 FileProvider（Android）/ 系统预览（iOS）交付。

- 优点：不碰 SAF/MediaStore/权限，两端行为一致；断点重下逻辑不变。
- 缺点：文件不直接出现在系统「下载」里，多一步分享。

### 方案 B：Android 走 MediaStore 写入系统 Download，iOS 走分享

- Android：下载完成后（或边下边写）通过 MediaStore 插入 `Download/` 集合；需要写少量 Kotlin 插件代码（Tauri 插件可桥接）。
- 优点：符合 Android 用户习惯，文件在系统下载里可见。
- 缺点：双端逻辑分叉，需要原生代码，维护成本高。

### 方案 C：保留 SAF 选路径，后端改写 content URI

- 前端仍弹 SAF 选择器拿 `content://` URI，后端通过 JNI/Kotlin 侧 `ContentResolver.openOutputStream` 写入。
- 优点：保留「用户选位置」心智。
- 缺点：需要自写原生桥接层，且把「流式导出到 URI」接进 `ExportMode::Copy` 之外的自定义导出路径，复杂度最高，iOS 侧语义还不一致。**不推荐**。

**建议：一期上方案 A，把「打开/分享」出口做掉；二期视用户反馈再叠加方案 B。**

---

## 4. 下载链路的代码级改造清单（方案 A 已实施，余项待做）

### 前端（`tracer-app/src`）

- [x] `App.vue` `downloadFile()`：桌面端保留 `save()`，移动端跳过（`is_mobile` 命令判断），不传 `outFileName`；
- [x] `App.vue`：移动端下载完成后不再 `removeDownloadTask`，卡片保留并提供「打开 / 分享 / 关闭」操作区；
- [ ] 新增「重试」动作：同一 ticker 重新生成 `task_id` 发起下载（后端 id 一次性约束不变）；
- [ ] 回前台时主动拉一次下载任务状态（需要后端补一个查询命令）。

### 后端（`tracer-app/src-tauri/src`）

- [x] `download` 命令：`out_file_name` 改为可选，移动端由后端用 `client_data_dir()/downloads/` 拼接导出路径（文件名净化 + 冲突加序号），并返回最终落盘路径供「打开 / 分享」；
- [x] `open_file` / `share_file` 命令（`file_share.rs`）：桌面走 `tauri-plugin-opener`（打开 / 文件夹中显示），Android 经 FileProvider 换 `content://` URI 后发 Intent（ACTION_VIEW / ACTION_SEND chooser），iOS 留桩；
- [ ] `run_download()`：导出前清理同 hash 旧导出；评估导出后清理 store 以解决双份占用；
- [ ] 停滞超时策略移动端放宽（如 60~120s），并在失败事件里带「可重试」标记；
- [ ] 新增 `query_download_tasks` 命令：供前端恢复时对齐状态；
- [ ] Android：评估前台服务保活下载（二期）。

#### 「打开 / 分享」原生桥接实现说明（file_share.rs）

- JNI 调度用 wry 的公开入口 `tauri::wry::prelude::dispatch`（与 tauri 内部 `run_on_android_context` 同机制），闭包在 Android 主线程执行，结果经 oneshot 带回；无需新增任何依赖（`jni` 由 `tauri::wry::prelude` 重导出）；
- Intent 流程：`FileProvider.getUriForFile(activity, "<包名>.fileprovider", file)` → ACTION_VIEW（`setDataAndType`，注意 `setType` 会清掉 data）/ ACTION_SEND + `createChooser`（`EXTRA_STREAM`）→ `addFlags(FLAG_GRANT_READ_URI_PERMISSION)`（内层与 chooser 都挂）→ `startActivity`；
- MIME 按扩展名猜测，未知类型给 `*/*` 让系统自行匹配；
- 需要下方「构建/配置」中的 FileProvider 配置才能在真机生效。

### 构建/配置

- [ ] `tauri android init` / `tauri ios init`，AndroidManifest 加 `INTERNET`、`ACCESS_NETWORK_STATE`；
- [ ] **FileProvider 配置**（`open_file`/`share_file` 依赖，`tauri android init` 后手动加到 `src-tauri/gen/android/`）：

  `app/src/main/AndroidManifest.xml` 的 `<application>` 内：

  ```xml
  <provider
      android:name="androidx.core.content.FileProvider"
      android:authorities="${applicationId}.fileprovider"
      android:exported="false"
      android:grantUriPermissions="true">
      <meta-data
          android:name="android.support.FILE_PROVIDER_PATHS"
          android:resource="@xml/file_paths" />
  </provider>
  ```

  `app/src/main/res/xml/file_paths.xml`（`client_data_dir()` = Tauri `app_data_dir()` = 应用私有 files 目录，`downloads/` 在其下）：

  ```xml
  <?xml version="1.0" encoding="utf-8"?>
  <paths>
      <files-path name="app_files" path="." />
  </paths>
  ```

  依赖确认：`androidx.core` 需在 `app/build.gradle.kts` 依赖里（Tauri 模板一般已含 `androidx.core:core-ktx`，缺则补）。

- [ ] iOS：`UIFileSharingEnabled`（如需文件 App 可见）、加密出口合规申报；QuickLook 预览 / 分享面板在 `file_share.rs` 留桩待接入。

---

## 5. 下载之外的其他移植问题（按阻塞程度）

> 详细推理见 2.x 同款分析，此处给结论与改法。

### 5.1 启动即崩：数据路径

`tracer-common/src/lib.rs` `get_data_path()` 的策略是「环境变量 → `env::current_dir()`」。Android 上 `current_dir()` 是只读的 `/`，导致：

- `lib.rs` 启动时 `simpledb::init_db(...tracer.db)` 直接 panic；
- `RecordService::new` 里 `FsStore::load(data_path)` 同样失败。

**改法**：路径来源改为注入式——桌面保持现状，移动端用 Tauri `app.path().app_data_dir()`，在 `run()` 里解析后传入 common 层，禁止 common 自行读 cwd。

### 5.2 环境变量接入失效

`get_env_config` 依赖 `TRACER_SERVER_ID` / `TRACER_NAME`，移动端没有设置进程环境变量的途径，autoConnect 永远落空。

**改法**：扫码（服务端公钥出二维码）或 deep link（`tracer://connect?key=...&name=...`）替代；手动输入兜底保留。

### 5.3 长连接与实时通知

QUIC 长连接 + `record-event` 推前端的模型在移动端后台必断。`NoteNotice` 触发的自动同步在后台收不到。

**改法**：一期接受「回前台重连 + 重新同步」，在生命周期 resume 回调里重建 `RecordService`；真要离线推送需引入 FCM/APNs，属架构级改动，单独立项。

### 5.4 网络环境

- Wi-Fi ↔ 蜂窝切换导致连接迁移/重连，需要监听系统网络回调；
- 若启用 mDNS 本地发现：iOS 需向 Apple 申请 multicast entitlement（审批制），Android 需 `MulticastLock`；仅用 N0 的 DNS/pkarr 发现则无此问题（当前 `presets::N0` 即属此类，见 6 节已验证项）。

### 5.5 工程与调试

- `rusqlite` bundled 需 NDK 交叉编译，配好工具链后验证；
- `tracing_subscriber::fmt()` 输出到 stdout 在移动端不可见，需接 logcat / os_log 后端；
- release `panic = "abort"` 下建议接崩溃上报；
- UI：safe-area（刘海）、软键盘顶起 `persistent` 对话框、触摸目标尺寸需回归。

---

## 6. 风险与待验证清单

| 项 | 不确定性 | 验证方式 |
| --- | --- | --- |
| tauri-plugin-dialog `save()` 在 Android/iOS 的实际返回形式 | 插件移动端能力随版本变化 | 真机跑 demo 确认是否 content URI |
| ~~tauri-plugin-opener `openPath` 打开私有文件~~ | 已查证：移动端仅支持 openUrl，openPath 不可用 | 改用 sharesheet / android-fs / 自写插件，见 2.6 |
| iroh-blobs 重下时复用已入库部分数据 | 影响「续传」宣传口径 | 下载中断后重下，观察流量 |
| QUIC 连接在蜂窝/Wi-Fi 切换后的存活 | 影响重连策略设计 | 真机切网测试 |
| ~~iroh N0 preset 是否含 mDNS~~ | 已查证：不含 mDNS（N0 = crypto + pkarr 发布/解析 + DNS 查询 + 默认 relay），无需 MulticastLock / multicast entitlement | 已查 iroh 1.4 源码（`endpoint/presets.rs`） |

---

## 7. 实施顺序建议

1. **P0 路径注入**：`app_data_dir()` 替代 cwd/环境变量 —— 不做这个 App 起不来；
2. **P0 下载改造（方案 A）**：去 save 对话框、私有目录导出、完成后打开/分享、失败重试入口；
3. **P1 接入方式**：扫码或 deep link 替代环境变量；
4. **P1 生命周期**：回前台重连 + 重同步 + 下载任务状态对齐；
5. **P2 体验**：前台服务保活下载、MediaStore 集成（方案 B）、崩溃上报与日志。
