//! Each interactive challenge has its own short-lived UI event loop.
//! Credentials and challenge URLs travel only over anonymous pipes.
use crate::Result;
use serde_json::Value;
use std::io::{BufRead, Write};
use zeroize::Zeroizing;

pub fn allowed(url: &str) -> bool {
    allowed_navigation(url, false)
}

fn allowed_navigation(url: &str, subframe: bool) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && (u.host_str() == Some("verify.proton.me")
                || (subframe && u.host_str() == Some("verify-api.proton.me")))
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

pub fn ask(kind: &str, url: &str) -> Result<Zeroizing<String>> {
    #[cfg(test)]
    {
        let _ = (kind, url);
        Err("Interactive verification unavailable in tests.".into())
    }
    #[cfg(not(test))]
    {
        use std::process::Stdio;
        // Tao exits the prompt process without running destructors. Keep ownership
        // here so WebView2 has released the profile before we remove it.
        let profile = (kind == "captcha").then(tempfile::tempdir).transpose()?;
        let mut child = maktab_kit::update::command_without_console(std::env::current_exe()?)
            .arg("--proton-prompt")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        serde_json::to_writer(
            child.stdin.take().ok_or("Missing verification pipe.")?,
            &serde_json::json!({"kind":kind,"url":url,"profile":profile.as_ref().map(|p|p.path())}),
        )?;
        let out = child.wait_with_output()?;
        if let Some(dir) = profile {
            // WebView2 helper processes may outlive their controller briefly.
            for _ in 0..60 {
                if std::fs::remove_dir_all(dir.path()).is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        if !out.status.success() {
            return Err(
                "Proton verification window unavailable. Check your system webview installation."
                    .into(),
            );
        }
        let answer = Zeroizing::new(String::from_utf8(out.stdout)?);
        if answer.is_empty() {
            return Err("Proton verification cancelled.".into());
        }
        Ok(answer)
    }
}

slint::slint! {
    #[edition = "1.19"]
    import { VerticalBox, HorizontalBox, Button, LineEdit } from "std-widgets.slint";

    export component Prompt inherits Window {
        title: "Bareed - Proton Mail";
        in property <string> question;
        in property <bool> secret: true;
        in property <bool> captcha;
        in property <bool> email;
        in property <bool> sms;
        private property <bool> choosing: captcha || email || sms;
        callback submit(string);
        width: 380px;

        VerticalBox {
            Text { text: root.question; wrap: word-wrap; }
            if root.captcha: Button { text: "CAPTCHA"; clicked => { root.submit("captcha"); } }
            if root.email: Button { text: "Email code"; clicked => { root.submit("email"); } }
            if root.sms: Button { text: "Text message"; clicked => { root.submit("sms"); } }
            entry := LineEdit {
                visible: !root.choosing;
                input-type: root.secret ? InputType.password : InputType.text;
                accepted => { root.submit(self.text); }
            }
            HorizontalBox {
                Button { text: "Cancel"; clicked => { root.submit(""); } }
                if !root.choosing: Button {
                    text: "Continue";
                    primary: true;
                    clicked => { root.submit(entry.text); }
                }
            }
        }
    }
}
pub fn run() -> Result<()> {
    use slint::ComponentHandle;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let input: Value = serde_json::from_str(&line)?;
    let label = match input["kind"].as_str() {
        Some("captcha") => {
            return captcha(input["url"].as_str().ok_or("Missing verification URL.")?, input["profile"].as_str().ok_or("Missing verification profile.")?)
        }
        Some("choose") => "Choose how to verify your Proton request.",
        Some("totp") => "Enter your Proton authenticator code.",
        Some("legacy") => "This older Proton key needs your mailbox password to unlock it. Bareed does not save this password.",
        Some("mailbox") => "Enter your separate Proton mailbox password.",
        Some("address") => "Enter an email address to receive a Proton verification code.",
        Some("phone") => "Enter a phone number with country code for Proton verification.",
        Some("email") => "Enter the verification code from Proton by email.",
        Some("sms") => "Enter the verification code from Proton by SMS.",
        _ => return Err("Unknown verification method.".into()),
    };
    let prompt = Prompt::new()?;
    prompt.set_question(label.into());
    if input["kind"] == "choose" {
        let methods = input["url"].as_str().unwrap_or_default();
        prompt.set_captcha(methods.split(',').any(|s| s == "captcha"));
        prompt.set_email(methods.split(',').any(|s| s == "email"));
        prompt.set_sms(methods.split(',').any(|s| s == "sms"));
    }
    prompt.set_secret(!matches!(input["kind"].as_str(), Some("address" | "phone")));
    // Two clicks or Enters can queue before the loop quits; only the first answer counts.
    let done = std::cell::RefCell::new(Once::default());
    prompt.on_submit(move |value| {
        if !done.borrow_mut().take() {
            return;
        }
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(value.as_bytes());
        let _ = out.flush();
        let _ = slint::quit_event_loop();
    });
    prompt.run()?;
    Ok(())
}
fn completion(origin: &str, data: &Value) -> Option<String> {
    let parsed;
    let data = if let Some(raw) = data.as_str() {
        parsed = serde_json::from_str::<Value>(raw).ok()?;
        &parsed
    } else {
        data
    };
    let answer = match (origin, data["type"].as_str()?) {
        ("https://verify-api.proton.me" | "https://verify.proton.me", "pm_captcha") => data,
        ("https://verify.proton.me", "HUMAN_VERIFICATION_SUCCESS")
            if data["payload"]["type"] == "captcha" =>
        {
            &data["payload"]
        }
        ("https://verify.proton.me", "captcha") => data,
        _ => return None,
    };
    answer["token"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() < 16384 && !t.contains(['\r', '\n']))
        .map(str::to_owned)
}

fn captcha(url: &str, profile: &str) -> Result<()> {
    use tao::{
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        window::WindowBuilder,
    };
    if !allowed(url) {
        return Err("Unexpected Proton verification page.".into());
    }
    let events = EventLoopBuilder::<String>::with_user_event().build();
    let proxy = events.create_proxy();
    let window = WindowBuilder::new()
        .with_title("Bareed - Proton verification")
        .with_inner_size(tao::dpi::LogicalSize::new(480., 620.))
        .build(&events)?;
    // Some WebKit IPC callbacks report the top URL even for subframes.
    // Only the top-frame initialization script knows the per-window nonce.
    let nonce = uuid::Uuid::new_v4().to_string();
    const COMPLETION: &str = r#"
        (() => {
            if (window !== window.top) return;
            if (location.origin !== 'https://verify.proton.me') {
                window.stop();
                return;
            }
            const webview = window.chrome?.webview;
            const send = webview ? webview.postMessage.bind(webview) : window.ipc.postMessage.bind(window.ipc);
            const forward = (origin, data) => {
                try { send(JSON.stringify({nonce: 'NONCE', origin, data})); } catch {}
            };
            window.addEventListener('message', e => {
                if (e.origin === location.origin || e.origin === 'https://verify-api.proton.me')
                    forward(e.origin, e.data);
            });
            // Proton sends objects directly on WebView2. Wry expects strings.
            if (webview) webview.postMessage = data => forward(location.origin, data);
        })();"#;
    let mut context = wry::WebContext::new(Some(profile.into()));
    let cancel = events.create_proxy();
    let builder = wry::WebViewBuilder::new_with_web_context(&mut context)
        .with_incognito(true)
        // WebKit sends every frame through this hook without a frame flag.
        // Enforce the stricter main-frame policy at navigation commit and
        // document start. WebView2's navigation hook is already top-only.
        .with_navigation_handler(|url| {
            allowed_navigation(&url, cfg!(any(target_os = "macos", target_os = "linux")))
        })
        .with_on_page_load_handler(move |_, url| {
            if !allowed(&url) {
                let _ = cancel.send_event(String::new());
            }
        })
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_initialization_script(COMPLETION.replace("NONCE", &nonce))
        .with_ipc_handler(move |req| {
            if !allowed(&req.uri().to_string()) {
                return;
            }
            let Ok(v) = serde_json::from_str::<Value>(req.body()) else {
                return;
            };
            if v["nonce"] != nonce {
                return;
            }
            if let Some(token) = completion(v["origin"].as_str().unwrap_or_default(), &v["data"]) {
                let _ = proxy.send_event(token);
            }
        })
        .with_url(url);
    #[cfg(target_os = "linux")]
    let view = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(
            window
                .default_vbox()
                .ok_or("Missing verification window.")?,
        )?
    };
    #[cfg(not(target_os = "linux"))]
    let view = builder.build(&window)?;
    // Proton posts the same solution more than once (pm_captcha, then
    // HUMAN_VERIFICATION_SUCCESS), and tao keeps delivering queued events
    // after Exit. Only the first completion or cancellation counts.
    let mut view = Some(view);
    let mut done = Once::default();
    events.run(move |event, _, flow| {
        let _keep_alive = &window;
        if done.finished() {
            *flow = ControlFlow::Exit;
            return;
        }
        *flow = ControlFlow::Wait;
        let finished = match event {
            Event::UserEvent(token) => {
                if done.take() {
                    let _ = std::io::stdout().lock().write_all(token.as_bytes());
                    let _ = std::io::stdout().flush();
                }
                true
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                done.take();
                true
            }
            _ => false,
        };
        if finished {
            // Close the WebView2 controller before exit so its profile folder can be removed.
            drop(view.take());
            *flow = ControlFlow::Exit;
        }
    })
}

/// A completion that can be claimed once.
#[derive(Default)]
struct Once(bool);
impl Once {
    fn take(&mut self) -> bool {
        !std::mem::replace(&mut self.0, true)
    }
    fn finished(&self) -> bool {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_first_completion_is_written() {
        let mut done = Once::default();
        assert!(!done.finished());
        assert!(done.take());
        assert!(done.finished());
        assert!(!done.take(), "a second pm_captcha or HUMAN_VERIFICATION_SUCCESS is ignored");
    }

    #[test]
    fn frame_origins() {
        assert!(allowed("https://verify.proton.me/?embed=true"));
        let api = "https://verify-api.proton.me/core/v4/captcha?test";
        assert!(!allowed(api));
        assert!(allowed_navigation(api, true));
        for bad in [
            "http://verify-api.proton.me",
            "https://verify.proton.me.attacker.test",
            "https://verify-api.proton.me:123",
            "https://user@verify.proton.me",
            "data:text/html,test",
        ] {
            assert!(!allowed_navigation(bad, true));
        }
    }

    #[test]
    fn completion_contract() {
        let top = "https://verify.proton.me";
        let api = "https://verify-api.proton.me";
        let success =
            json!({"type":"HUMAN_VERIFICATION_SUCCESS","payload":{"type":"captcha","token":"ok"}});
        let captcha = json!({"type":"pm_captcha","token":"ok"});
        for (origin, data) in [(top, &success), (api, &captcha)] {
            for value in [data.clone(), json!(data.to_string())] {
                assert_eq!(completion(origin, &value).as_deref(), Some("ok"));
                assert!(completion("https://foreign.test", &value).is_none());
            }
        }
        assert!(completion(api, &success).is_none());
        assert!(completion(top, &json!({"type":"captcha","token":"a\nb"})).is_none());
        assert!(completion(
            top,
            &json!({"type":"HUMAN_VERIFICATION_SUCCESS","payload":{"type":"email","token":"ok"}})
        )
        .is_none());
    }
}
