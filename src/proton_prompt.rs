//! Each interactive challenge has its own short-lived UI event loop.
//! Credentials and challenge URLs travel only over anonymous pipes.
use crate::Result;
use serde_json::Value;
use std::io::{BufRead, Write};
use zeroize::Zeroizing;

pub fn allowed(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str() == Some("verify.proton.me")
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
        use std::process::{Command, Stdio};
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--proton-prompt")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        serde_json::to_writer(
            child.stdin.take().ok_or("Missing verification pipe.")?,
            &serde_json::json!({"kind":kind,"url":url}),
        )?;
        let out = child.wait_with_output()?;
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
 title:"Bareed - Proton Mail";
 in property <string> question;
 in property <bool> secret:true;
 callback submit(string);
 width:380px;
 VerticalBox {
 Text {text:root.question;wrap:word-wrap;}
 entry:=LineEdit {input-type:root.secret ? InputType.password : InputType.text;accepted=>{root.submit(self.text);}}
 HorizontalBox {
 Button {text:"Cancel"; clicked=>{root.submit("");}}
 Button {text:"Continue";primary:true; clicked=>{root.submit(entry.text);}}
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
            return captcha(input["url"].as_str().ok_or("Missing verification URL.")?)
        }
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
    prompt.set_secret(!matches!(input["kind"].as_str(), Some("address" | "phone")));
    prompt.on_submit(|value| {
        let _ = std::io::stdout().lock().write_all(value.as_bytes());
        let _ = slint::quit_event_loop();
    });
    prompt.run()?;
    Ok(())
}
fn captcha(url: &str) -> Result<()> {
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
    let builder=wry::WebViewBuilder::new()
 .with_incognito(true)
 .with_navigation_handler(|url|allowed(&url))
 .with_new_window_req_handler(|_,_|wry::NewWindowResponse::Deny)
 .with_initialization_script(r#"
 if (window === window.top && location.origin === 'https://verify.proton.me') {
 window.addEventListener('message', e => {
 if (e.origin !== location.origin) return;
 let data = e.data;
 if (typeof data === 'string') { try { data = JSON.parse(data); } catch { return; } }
 const answer = data?.payload ?? data;
 if (['captcha','pm_captcha'].includes(answer?.type) && typeof answer.token === 'string') window.ipc.postMessage(JSON.stringify({type:'captcha',token:answer.token}));
 });
 }"#)
 .with_ipc_handler(move |req|{
 if !allowed(&req.uri().to_string()){return}
 if let Ok(v)=serde_json::from_str::<Value>(req.body()){
 if v["type"]=="captcha"{
 if let Some(token)=v["token"].as_str().filter(|t|!t.is_empty()&&t.len()<16384 && !t.contains(['\r','\n'])){
 let _=proxy.send_event(token.to_owned());
 }
 }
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
    events.run(move |event, _, flow| {
        let _keep_alive = (&window, &view);
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(token) => {
                let _ = std::io::stdout().lock().write_all(token.as_bytes());
                let _ = std::io::stdout().flush();
                *flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *flow = ControlFlow::Exit,
            _ => {}
        }
    })
}
