//! 下载完成后的「打开 / 分享」交付（docs/mobile-porting.md 方案 A 第 3 步）。
//!
//! - 桌面：打开走系统默认程序（tauri-plugin-opener），分享退化为「在文件夹中显示」；
//! - Android：文件在应用私有目录，外部应用无权直读，须经 FileProvider 换取 `content://`
//!   URI 后发 Intent（ACTION_VIEW / ACTION_SEND chooser）。authority 约定为 `<包名>.fileprovider`，
//!   manifest 与 file_paths 配置见 docs/mobile-porting.md §4 构建/配置；
//! - iOS：QuickLook 预览 / 分享面板待接入（暂返回未实现）。

use std::path::Path;

/// 文件不存在时统一报错；返回值供各平台分支复用
fn ensure_file(path: &str) -> Result<&Path, String> {
    let p = Path::new(path);
    if p.is_file() {
        Ok(p)
    } else {
        Err(format!("file not found: {path}"))
    }
}

// ---------- 桌面 ----------

/// 用系统默认程序打开已下载文件
#[cfg(not(mobile))]
pub async fn open_with_system(path: &str) -> Result<(), String> {
    let p = ensure_file(path)?;
    tauri_plugin_opener::open_path(p, None::<&str>).map_err(|e| e.to_string())
}

/// 桌面无分享面板语义，退化为「在文件夹中显示」
#[cfg(not(mobile))]
pub async fn share_with_system(path: &str) -> Result<(), String> {
    let p = ensure_file(path)?;
    tauri_plugin_opener::reveal_item_in_dir(p).map_err(|e| e.to_string())
}

// ---------- Android ----------

#[cfg(target_os = "android")]
pub async fn open_with_system(path: &str) -> Result<(), String> {
    ensure_file(path)?;
    android::send_file_intent(path, android::IntentKind::View).await
}

#[cfg(target_os = "android")]
pub async fn share_with_system(path: &str) -> Result<(), String> {
    ensure_file(path)?;
    android::send_file_intent(path, android::IntentKind::Share).await
}

/// Android：经 FileProvider 换 `content://` URI 后发系统 Intent
#[cfg(target_os = "android")]
mod android {
    use std::{path::Path, time::Duration};
    use tauri::wry::prelude::{
        JNIEnv, JObject, JString,
        dispatch,
        jni::{self, objects::JValue},
    };

    /// `Intent.FLAG_GRANT_READ_URI_PERMISSION`：授权对方只读，否则对方读不到私有目录文件
    const FLAG_GRANT_READ: i32 = 0x0000_0001;

    pub enum IntentKind {
        /// ACTION_VIEW：交给系统默认程序打开
        View,
        /// ACTION_SEND + chooser：系统分享面板
        Share,
    }

    /// JNI 调度走 wry 的 `dispatch`（与 tauri 内部 `run_on_android_context` 同机制），
    /// 闭包在 Android 主线程执行，结果经 oneshot 带回命令调用方
    pub async fn send_file_intent(path: &str, kind: IntentKind) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let path = path.to_owned();
        dispatch(move |env, activity, _webview| {
            let _ = tx.send(fire_intent(env, activity, &path, kind));
        });
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .map_err(|_| "timed out waiting for android main thread".to_string())?
            .map_err(|_| "android main thread dropped the intent result".to_string())?
    }

    /// FileProvider.getUriForFile 换 URI → 组 Intent → startActivity。
    /// authority 为 `<包名>.fileprovider`，与 manifest 配置约定一致
    fn fire_intent(
        env: &mut JNIEnv,
        activity: &JObject,
        path: &str,
        kind: IntentKind,
    ) -> Result<(), String> {
        if activity.is_null() {
            return Err("android activity is not available".to_string());
        }
        (|| -> jni::errors::Result<()> {
            // File file = new File(path)
            let jpath = env.new_string(path)?;
            let file = env.new_object("java/io/File", "(Ljava/lang/String;)V", &[(&jpath).into()])?;

            // authority = getPackageName() + ".fileprovider"
            let pkg = env
                .call_method(activity, "getPackageName", "()Ljava/lang/String;", &[])?
                .l()?;
            let pkg = JString::from(pkg);
            let pkg = env.get_string(&pkg)?.to_str().unwrap_or_default().to_owned();
            let authority = env.new_string(format!("{pkg}.fileprovider"))?;

            // Uri uri = FileProvider.getUriForFile(activity, authority, file)
            let uri = env
                .call_static_method(
                    "androidx/core/content/FileProvider",
                    "getUriForFile",
                    "(Landroid/content/Context;Ljava/lang/String;Ljava/io/File;)Landroid/net/Uri;",
                    &[activity.into(), (&authority).into(), (&file).into()],
                )?
                .l()?;

            let mime = env.new_string(guess_mime(path))?;
            let intent = match kind {
                IntentKind::Share => {
                    // new Intent(ACTION_SEND) → setType → putExtra(EXTRA_STREAM, uri)
                    let action = env.new_string("android.intent.action.SEND")?;
                    let send = env
                        .new_object("android/content/Intent", "(Ljava/lang/String;)V", &[(&action).into()])?;
                    let _ = env
                        .call_method(
                            &send,
                            "setType",
                            "(Ljava/lang/String;)Landroid/content/Intent;",
                            &[(&mime).into()],
                        )?
                        .l()?;
                    let extra = env.new_string("android.intent.extra.STREAM")?;
                    let _ = env
                        .call_method(
                            &send,
                            "putExtra",
                            "(Ljava/lang/String;Landroid/os/Parcelable;)Landroid/content/Intent;",
                            &[(&extra).into(), (&uri).into()],
                        )?
                        .l()?;
                    let _ = env
                        .call_method(
                            &send,
                            "addFlags",
                            "(I)Landroid/content/Intent;",
                            &[JValue::Int(FLAG_GRANT_READ)],
                        )?
                        .l()?;
                    // Intent.createChooser(send, null)；chooser 上也挂授权标志（部分 ROM 只认外层）
                    let null = JObject::null();
                    let chooser = env
                        .call_static_method(
                            "android/content/Intent",
                            "createChooser",
                            "(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;",
                            &[(&send).into(), (&null).into()],
                        )?
                        .l()?;
                    let _ = env
                        .call_method(
                            &chooser,
                            "addFlags",
                            "(I)Landroid/content/Intent;",
                            &[JValue::Int(FLAG_GRANT_READ)],
                        )?
                        .l()?;
                    chooser
                }
                IntentKind::View => {
                    // new Intent(ACTION_VIEW) → setDataAndType(uri, mime)。
                    // 注意不能用 (String, Uri) 构造后再 setType：setType 会清掉 data
                    let action = env.new_string("android.intent.action.VIEW")?;
                    let intent = env
                        .new_object("android/content/Intent", "(Ljava/lang/String;)V", &[(&action).into()])?;
                    let _ = env
                        .call_method(
                            &intent,
                            "setDataAndType",
                            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;",
                            &[(&uri).into(), (&mime).into()],
                        )?
                        .l()?;
                    let _ = env
                        .call_method(
                            &intent,
                            "addFlags",
                            "(I)Landroid/content/Intent;",
                            &[JValue::Int(FLAG_GRANT_READ)],
                        )?
                        .l()?;
                    intent
                }
            };
            env.call_method(
                activity,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[(&intent).into()],
            )?;
            Ok(())
        })()
        .map_err(|e| format!("android intent failed: {e}"))
    }

    /// 按扩展名猜 MIME；未知类型给 `*/*` 让系统自行匹配
    fn guess_mime(path: &str) -> &'static str {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "wav" => "audio/wav",
            "mp3" => "audio/mpeg",
            "m4a" => "audio/mp4",
            "flac" => "audio/flac",
            "ogg" | "oga" => "audio/ogg",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "pdf" => "application/pdf",
            "txt" => "text/plain",
            "md" => "text/markdown",
            "json" => "application/json",
            "zip" => "application/zip",
            _ => "*/*",
        }
    }
}

// ---------- iOS ----------

#[cfg(target_os = "ios")]
pub async fn open_with_system(path: &str) -> Result<(), String> {
    let _ = ensure_file(path)?;
    Err("iOS file preview (QuickLook) is not implemented yet".to_string())
}

#[cfg(target_os = "ios")]
pub async fn share_with_system(path: &str) -> Result<(), String> {
    let _ = ensure_file(path)?;
    Err("iOS share sheet (UIActivityViewController) is not implemented yet".to_string())
}
