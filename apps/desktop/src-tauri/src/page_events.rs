use tauri::{Config, Manager};

const MAIN_WINDOW: &str = "main";

pub(crate) fn main_origin(config: &Config) -> String {
    if tauri::is_dev()
        && let Some(url) = &config.build.dev_url
    {
        return url.origin().ascii_serialization();
    }
    if cfg!(windows) {
        let https = config
            .app
            .windows
            .iter()
            .any(|window| window.label == MAIN_WINDOW && window.use_https_scheme);
        if https {
            "https://tauri.localhost".into()
        } else {
            "http://tauri.localhost".into()
        }
    } else {
        "tauri://localhost".into()
    }
}

pub(crate) fn event_script(
    origin: &str,
    name: &str,
    detail: &impl serde::Serialize,
) -> serde_json::Result<String> {
    let origin = serde_json::to_string(origin)?;
    let name = serde_json::to_string(name)?;
    let detail = serde_json::to_string(detail)?;
    Ok(format!(
        "if (this.location.protocol + '//' + this.location.host === {origin}) {{\
           this.dispatchEvent(new CustomEvent({name}, {{ detail: {detail} }}));\
         }}"
    ))
}

pub(crate) fn dispatch(app: &tauri::AppHandle, name: &'static str, detail: &impl serde::Serialize) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW)
        && let Ok(script) = event_script(&main_origin(app.config()), name, detail)
    {
        // Check the origin in the document that actually receives the script.
        let _ = window.eval(script);
    }
}

#[cfg(test)]
mod tests {
    use super::event_script;

    #[test]
    fn guarded_custom_event() {
        let detail = serde_json::json!({"name":"a\"b\n中"});
        for name in [
            "discovery-changed",
            "transfers-changed",
            "transfer-progress",
            "file-drag",
            "titlebar-changed",
        ] {
            let js = event_script("http://127.0.0.1:1420", name, &detail).unwrap();
            assert!(js.starts_with(
                "if (this.location.protocol + '//' + this.location.host === \"http://127.0.0.1:1420\") {"
            ));
            assert!(js.contains(&format!(
                "this.dispatchEvent(new CustomEvent(\"{name}\", {{ detail: {detail} }}))"
            )));
        }
    }
}
