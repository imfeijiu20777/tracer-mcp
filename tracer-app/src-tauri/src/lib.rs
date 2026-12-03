use tokio::sync::{Mutex, RwLock};
use anyhow::Result;
use iroh_blobs::ticket::BlobTicket;
use std::{path::{Path, PathBuf}, sync::Arc};
use tracing_subscriber::EnvFilter;
use crate::service::RecordService;
// common 的 cwd 解析在移动端不可用，按平台门控导入（见 client_data_dir）
#[cfg(not(mobile))]
use common::{Role, get_data_path};
use common::{note_obj::ZNote, payload::Payload, simpledb::{self, UserTicket}};
use tauri::{Emitter, Manager};
use tracing::info;
// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
mod file_share;
mod service;
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}
struct AppState {
    service: Mutex<Option<RecordService>>,
    name: RwLock<Option<String>>,
    // 本地笔记库（与服务端同构），离线可用
    db: Arc<Mutex<rusqlite::Connection>>,
}
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    init_tracing();
    tauri::Builder::default()
        // db 目录按平台切换（移动端要拿 app 默认目录），只能在 setup 里拿到 AppHandle，
        // 故 db 初始化与 State 注册一并挪进来
        .setup(|app| {
            let db = simpledb::init_db(client_data_dir(app.handle()).join("tracer.db"))
                .expect("failed to init client note db");
            app.manage(AppState {
                service: Mutex::new(None),
                name: RwLock::new(None),
                db: Arc::new(Mutex::new(db)),
            });
            Ok(())
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            greet,
            init_server,
            get_user_ticket,
            save_user_ticket,
            logout,
            query_records,
            set_name,
            download,
            is_mobile,
            open_file,
            share_file,
            list_notes,
            add_note,
            update_note,
            delete_note,
            sync_notes])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// 客户端数据目录（按平台切换）：
/// - PC 桌面：走 common 默认解析（环境变量 → cwd/tracer_client_data）；
/// - 移动端（Android/iOS）：走 Tauri 的 app 默认数据目录（应用私有目录），
///   Android 上 cwd 是只读的 `/`，common 的 cwd 兜底会直接崩（docs/mobile-porting.md §5.1）
#[cfg(not(mobile))]
fn client_data_dir(_app: &tauri::AppHandle) -> PathBuf {
    get_data_path(Role::Client)
}

/// 移动端客户端数据目录：Tauri 的 app 默认数据目录（应用私有目录），说明见上方
#[cfg(mobile)]
fn client_data_dir(app: &tauri::AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .expect("failed to resolve app data dir")
}

fn init_tracing() {
    tracing_subscriber::fmt()
        // 用 RUST_LOG 环境变量控制级别，默认 info
        .with_env_filter(
            EnvFilter::from_default_env()
                .add_directive(tracing::Level::INFO.into()),
        )
        .init();
}
/// 以服务端公钥建连：地址经 N0 地址发现（pkarr）解析，公钥重启不变
#[tauri::command]
async fn init_server(
    server_id: String,
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    // 重新登录/重建连接前先拆掉旧服务（幂等），保证旧的 init_server 被关闭
    if let Some(old) = state.service.lock().await.take() {
        old.shutdown().await;
    }
    // ① 解构出 service 和 receiver（错误转成 String，否则编译不过：
    //    iroh 的错误类型没实现 serde::Serialize，不能直接 ?）
    // blobs 存储目录放在应用数据目录下，注意要在 app 被 move 进 spawn 之前取
    let data_path = client_data_dir(&app);
    info!(data_path = ?data_path, "using client data path");
    let (service, mut rx) = RecordService::new(server_id, data_path)
        .await
        .map_err(|e| e.to_string())?;
    info!("init RecordService success");
    // ② spawn 消费循环，把消息推给前端
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            // RecordEvent 需要 #[derive(serde::Serialize)] 或 serde_json 能序列化
            if let Err(e) = app.emit("record-event", &event) {
                eprintln!("emit failed: {}", e);
            }
        }
    });
    // ③ 短持锁写入 State
    let _ = state.service.lock().await.insert(service);
    Ok(())
}

/// 查询已保存的登录凭证（user_ticket 单行表）：启动与退出登录后由前端填充登录页
#[tauri::command]
async fn get_user_ticket(state: tauri::State<'_, AppState>) -> Result<Option<UserTicket>, String> {
    let db = state.db.lock().await;
    simpledb::get_user_ticket(&db).map_err(|e| e.to_string())
}

/// 保存登录凭证（账号 + ticket）到 SQLite 单行表：首次输入或换号登录时整体替换
#[tauri::command]
async fn save_user_ticket(
    name: String,
    ticket: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let db = state.db.lock().await;
    simpledb::insert_user_ticket(&db, &name, &ticket).map_err(|e| e.to_string())?;
    Ok(())
}

/// 退出登录：关闭 init_server 建立的连接服务并清空本地名称；
/// 重新登录由 init_server 重建服务，凭证保留在 SQLite 供登录页填充
#[tauri::command]
async fn logout(state: tauri::State<'_, AppState>) -> Result<(), String> {
    if let Some(service) = state.service.lock().await.take() {
        service.shutdown().await;
    }
    let _ = state.name.write().await.take();
    Ok(())
}

/// 查询当前连接已接收并解析的所有消息记录
#[tauri::command]
async fn query_records(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<Payload>, String> {
    let guard = state.service.lock().await;
    let service = guard.as_ref().ok_or("service not initialized, call init_server first")?;
    Ok(service.query_records().await)
}
/// 调用设置名称
#[tauri::command]
async fn set_name(name: String, state: tauri::State<'_, AppState>) -> Result<(), String> {
    // 先记录到本地状态（未连接时笔记 CRUD 也能用）
    let _ = state.name.write().await.insert(name.clone());
    // 已连接才把名称以 Payload::Name 发送给服务端
    let mut guard = state.service.lock().await;
    if let Some(service) = guard.as_mut() {
        service
            .send_message(Payload::Name(name))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
/// 进行下载
///
/// `Payload::FileNotice` 是枚举的一个变体（值级别的路径），并不是一个类型，
/// 所以不能直接写在参数位置做类型标注。这里改成接收下载真正需要的字段：
/// `ticker` 是 FileNotice 里携带的 BlobTicket 编码字符串，解析后交给下载器。
/// `out_file_name` 为桌面端通过保存对话框选出的完整路径（含文件名）；
/// 移动端传 None，由后端导出到 `<数据目录>/downloads/<file_name>`（冲突加序号），
/// 见 docs/mobile-porting.md 方案 A。
/// `task_id` 是前端为本次下载生成的唯一任务 id，后端用它推送进度并拒绝重复提交。
/// 返回最终落盘路径（移动端可能是加序号后的路径），供前端「打开 / 分享」。
#[tauri::command]
async fn download(
    task_id: String,
    ticker: String,
    file_name: String,
    out_file_name: Option<String>,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    let guard = state.service.lock().await;
    let service = guard.as_ref().ok_or("service not initialized, call init_server first")?;
    let ticket = ticker.parse::<BlobTicket>().map_err(|e| e.to_string())?;
    // 桌面端传保存对话框选出的完整路径；移动端传 None 走默认目录
    let out_path = match out_file_name.filter(|s| !s.trim().is_empty()) {
        Some(p) => PathBuf::from(p),
        None => resolve_default_out_path(&client_data_dir(&app).join("downloads"), &file_name)?,
    };
    service
        .download(task_id, ticket, &out_path)
        .await
        // 完整错误链透传给调用方，避免 iroh-blobs 吞掉底层 os error 详情
        .map_err(|e| format!("{e:#}"))?;
    Ok(out_path.to_string_lossy().into_owned())
}

/// 移动端缺省导出路径解析：`<downloads>/<文件名>`；
/// 只取文件名并替换文件系统非法字符，冲突时按 `name (1).ext` 加序号
fn resolve_default_out_path(dir: &Path, file_name: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("failed to create downloads dir: {e}"))?;
    // 只取文件名部分，剥掉可能携带的路径成分
    let base = Path::new(file_name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut safe: String = base
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    safe = safe.trim().trim_matches('.').to_string();
    if safe.is_empty() {
        safe = "download".to_string();
    }
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return Ok(candidate);
    }
    // 冲突加序号：name.ext → name (1).ext
    let stem = Path::new(&safe)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    let ext = Path::new(&safe)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..u32::MAX {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("too many duplicate file names in downloads dir".to_string())
}

/// 是否移动端（Android/iOS 构建）：前端据此跳过保存对话框等桌面交互
#[tauri::command]
fn is_mobile() -> bool {
    cfg!(mobile)
}

/// 用系统默认程序打开已下载文件（移动端经 FileProvider 换 URI 发 Intent）
#[tauri::command]
async fn open_file(path: String) -> Result<(), String> {
    file_share::open_with_system(&path).await
}

/// 把已下载文件交给系统分享（Android Sharesheet；桌面退化为「在文件夹中显示」）
#[tauri::command]
async fn share_file(path: String) -> Result<(), String> {
    file_share::share_with_system(&path).await
}

/// 笔记 owner：取本地 name，未设置报错
async fn owner_of(state: &tauri::State<'_, AppState>) -> Result<String, String> {
    state
        .name
        .read()
        .await
        .clone()
        .ok_or_else(|| "name not set, call set_name first".to_string())
}

/// 查询本地笔记（不含墓碑）
#[tauri::command]
async fn list_notes(state: tauri::State<'_, AppState>) -> Result<Vec<ZNote>, String> {
    let owner = owner_of(&state).await?;
    let db = state.db.lock().await;
    simpledb::list_notes_by_name(&db, &owner).map_err(|e| e.to_string())
}

/// 新增本地笔记
#[tauri::command]
async fn add_note(
    title: Option<String>,
    content: String,
    state: tauri::State<'_, AppState>,
) -> Result<i64, String> {
    let owner = owner_of(&state).await?;
    let db = state.db.lock().await;
    simpledb::add_note(&db, &owner, title.as_deref(), &content).map_err(|e| e.to_string())
}

/// 更新本地笔记（同时复活墓碑）
#[tauri::command]
async fn update_note(
    id: i64,
    title: Option<String>,
    content: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let db = state.db.lock().await;
    simpledb::update_note(&db, id, title.as_deref(), &content).map_err(|e| e.to_string())?;
    Ok(())
}

/// 删除本地笔记（墓碑，随同步传播到服务端）
#[tauri::command]
async fn delete_note(id: i64, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let owner = owner_of(&state).await?;
    let db = state.db.lock().await;
    simpledb::delete_note(&db, &owner, id).map_err(|e| e.to_string())?;
    Ok(())
}

/// 两阶段增量同步：元数据先行、差异全量行双向分块补齐，
/// 应用服务器侧差异到本地，并返回最新列表供前端刷新
#[tauri::command]
async fn sync_notes(state: tauri::State<'_, AppState>) -> Result<Vec<ZNote>, String> {
    let owner = owner_of(&state).await?;
    let notes = {
        let db = state.db.lock().await;
        simpledb::list_all_notes(&db, &owner).map_err(|e| e.to_string())?
    };
    let outcome = {
        let guard = state.service.lock().await;
        let service = guard
            .as_ref()
            .ok_or("service not initialized, call init_server first")?;
        service
            .sync_notes(&owner, notes)
            .await
            .map_err(|e| format!("{e:#}"))?
    };
    {
        let db = state.db.lock().await;
        simpledb::apply_sync_result(&db, &owner, &outcome.give, &outcome.tombstones)
            .map_err(|e| e.to_string())?;
    }
    let db = state.db.lock().await;
    simpledb::list_notes_by_name(&db, &owner).map_err(|e| e.to_string())
}