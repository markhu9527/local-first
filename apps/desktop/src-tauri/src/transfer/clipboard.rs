use tauri::AppHandle;
use tauri_plugin_clipboard_manager::{ClipboardExt, Error as ClipboardError};
use tokio::task::spawn_blocking;
use uuid::Uuid;

use super::TransferError;
use super::send::validate_text;

fn read_error(error: ClipboardError) -> TransferError {
    use ClipboardError::Clipboard;

    // 插件只保留底层错误的字符串，用同一版本的转换结果精确匹配。
    let missing = ClipboardError::from(arboard::Error::ContentNotAvailable);
    match (error, missing) {
        (Clipboard(actual), Clipboard(expected)) if actual == expected => {
            TransferError::NoClipboardText
        }
        _ => TransferError::ClipboardReadFailed,
    }
}

async fn read_with(
    read_text: impl FnOnce() -> Result<String, ClipboardError> + Send + 'static,
) -> Result<String, TransferError> {
    let text = spawn_blocking(move || read_text().map_err(read_error))
        .await
        .map_err(|_| TransferError::ClipboardReadFailed)??;
    if text.is_empty() {
        return Err(TransferError::NoClipboardText);
    }
    validate_text(&text)?;
    Ok(text)
}

pub(super) async fn read(app: AppHandle) -> Result<String, TransferError> {
    read_with(move || app.clipboard().read_text()).await
}

pub(super) async fn send(
    read: impl Future<Output = Result<String, TransferError>>,
    send_text: impl AsyncFnOnce(String) -> Result<Uuid, TransferError>,
) -> Result<Uuid, TransferError> {
    send_text(read.await?).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TextAction {
    Copy,
    View,
}

#[derive(serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum TextResult {
    Copied,
    View { text: String, copy_failed: bool },
}

impl TextResult {
    pub(super) fn into_copy_result(self) -> Result<(), TransferError> {
        match self {
            Self::Copied => Ok(()),
            Self::View { .. } => Err(TransferError::ClipboardWriteFailed),
        }
    }
}

fn deliver(
    action: TextAction,
    text: String,
    write: impl FnOnce(&str) -> Result<(), TransferError>,
) -> TextResult {
    let should_copy = matches!(action, TextAction::Copy);
    if should_copy && write(&text).is_ok() {
        return TextResult::Copied;
    }
    TextResult::View {
        text,
        copy_failed: should_copy,
    }
}

async fn deliver_on_worker(
    action: TextAction,
    text: String,
    write: impl FnOnce(&str) -> Result<(), TransferError> + Send + 'static,
) -> TextResult {
    if matches!(action, TextAction::View) {
        return deliver(action, text, write);
    }
    if validate_text(&text).is_ok() {
        // 仅在写入期间保留一份原文（最多 1 MiB），工作线程异常时也能回退查看。
        let copy = text.clone();
        if let Ok(result) = spawn_blocking(move || deliver(action, copy, write)).await {
            return result;
        }
    }
    TextResult::View {
        text,
        copy_failed: true,
    }
}

pub(super) async fn deliver_text(app: AppHandle, action: TextAction, text: String) -> TextResult {
    deliver_on_worker(action, text, move |text| {
        app.clipboard()
            .write_text(text)
            .map_err(|_| TransferError::ClipboardWriteFailed)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn clipboard_read_errors() {
        assert_eq!(
            read_error(arboard::Error::ContentNotAvailable.into()),
            TransferError::NoClipboardText
        );
        assert_eq!(
            read_error(arboard::Error::ClipboardOccupied.into()),
            TransferError::ClipboardReadFailed
        );
        let other = ClipboardError::Clipboard(format!("{}!", arboard::Error::ContentNotAvailable));
        assert_eq!(
            json!(read_error(other)),
            json!({"code":"clipboardReadFailed"})
        );
        assert_eq!(
            read_with(|| Ok(String::new())).await,
            Err(TransferError::NoClipboardText)
        );
        let caller = std::thread::current().id();
        let whitespace = read_with(move || {
            assert_ne!(std::thread::current().id(), caller);
            Ok(" \t\n".into())
        })
        .await;
        assert_eq!(whitespace.unwrap(), " \t\n");
        let limit = "🙂".repeat(262_144);
        assert_eq!(read_with(|| Ok("🙂".repeat(262_144))).await.unwrap(), limit);
        assert_eq!(
            read_with(move || Ok(limit + "a")).await,
            Err(TransferError::TextTooLarge)
        );
        assert_eq!(
            read_with(|| panic!("模拟读取线程异常")).await,
            Err(TransferError::ClipboardReadFailed)
        );
    }

    #[tokio::test]
    async fn clipboard_prefill_and_send_only_use_plain_text() {
        // 模拟系统只返回纯文本格式，未提供此格式时插件报告 ContentNotAvailable。
        for (formats, plain) in [
            ("HTML + text", Some(" 甲\r\n")),
            ("files + text", Some(r"C:\样本.txt")),
            ("files", None),
            ("image", None),
        ] {
            let read_text = move || {
                plain
                    .map(str::to_owned)
                    .ok_or_else(|| arboard::Error::ContentNotAvailable.into())
            };
            let prefill = read_with(read_text).await;
            let mut sent = Vec::new();
            let result = send(read_with(read_text), async |text| {
                sent.push(text);
                Ok(Uuid::nil())
            })
            .await;
            if let Some(expected) = plain {
                assert_eq!(prefill.unwrap(), expected, "{formats}");
                assert_eq!(result.unwrap(), Uuid::nil());
                assert_eq!(sent, [expected], "{formats}");
            } else {
                assert_eq!(prefill, Err(TransferError::NoClipboardText), "{formats}");
                assert_eq!(result, Err(TransferError::NoClipboardText), "{formats}");
                assert!(sent.is_empty(), "{formats}");
            }
        }
    }

    #[test]
    fn clipboard_fallback() {
        let mut writes = 0;
        let action = serde_json::from_str::<TextAction>(r#""copy""#).unwrap();
        let result = deliver(action, "甲\n".into(), |text| {
            writes += 1;
            assert_eq!(text, "甲\n");
            Err(TransferError::ClipboardWriteFailed)
        });
        assert_eq!(writes, 1);
        assert_eq!(
            json!(result),
            json!({"kind":"view","text":"甲\n","copyFailed":true})
        );
        let copied = deliver(TextAction::Copy, "乙".into(), |text| {
            writes += 1;
            assert_eq!(text, "乙");
            Ok(())
        });
        assert_eq!(writes, 2);
        assert_eq!(json!(copied), json!({"kind":"copied"}));
        let action = serde_json::from_str::<TextAction>(r#""view""#).unwrap();
        let view = deliver(action, "丙".into(), |_| panic!("查看不应写剪贴板"));
        assert_eq!(
            json!(view),
            json!({"kind":"view","text":"丙","copyFailed":false})
        );
    }

    #[tokio::test]
    async fn clipboard_worker_failure_keeps_original() {
        let result = deliver_on_worker(TextAction::Copy, "\t甲🙂\n".into(), |_| {
            panic!("模拟写入线程异常")
        })
        .await;
        assert_eq!(
            json!(result),
            json!({"kind":"view","text":"\t甲🙂\n","copyFailed":true})
        );
    }

    #[tokio::test]
    async fn clipboard_manual_copy_validates_before_writing() {
        for text in [String::new(), "a".repeat(1_048_577)] {
            let result = deliver_on_worker(TextAction::Copy, text, |_| Ok(())).await;
            assert_eq!(
                result.into_copy_result(),
                Err(TransferError::ClipboardWriteFailed)
            );
        }
        let failed = deliver(TextAction::Copy, "甲".into(), |_| {
            Err(TransferError::ClipboardWriteFailed)
        });
        assert_eq!(
            json!(failed.into_copy_result().unwrap_err()),
            json!({"code":"clipboardWriteFailed"})
        );
        let caller = std::thread::current().id();
        deliver_on_worker(TextAction::Copy, "\t甲🙂\n".into(), move |text| {
            assert_ne!(std::thread::current().id(), caller);
            assert_eq!(text, "\t甲🙂\n");
            Ok(())
        })
        .await
        .into_copy_result()
        .unwrap();
    }
}
