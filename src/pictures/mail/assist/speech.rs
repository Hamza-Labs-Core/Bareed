//! Each playback owns one local process. Mail travels over stdin only.
use std::{
    io::{self, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Control {
    Pause,
    Resume,
    Stop,
}

trait Engine {
    fn finished(&mut self) -> io::Result<bool>;
    fn control(&mut self, control: Control) -> io::Result<()>;
}

fn playback(engine: &mut impl Engine, commands: Receiver<Control>) -> io::Result<()> {
    loop {
        if engine.finished()? {
            return Ok(());
        }
        match commands.recv_timeout(Duration::from_millis(100)) {
            Ok(Control::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(control) => engine.control(control)?,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

struct Local(Child);
impl Drop for Local {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(windows)]
fn engine(arabic: bool, speed: i32) -> Command {
    use std::os::windows::process::CommandExt;
    // Windows PowerShell's desktop SpeechSynthesizer uses installed SAPI voices.
    let mut cmd = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    cmd.creation_flags(0x08000000).args(["-NoLogo","-NonInteractive","-NoProfile","-Command",r#"
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Speech
$s=New-Object System.Speech.Synthesis.SpeechSynthesizer
$v=$s.GetInstalledVoices() | Where-Object { $_.Enabled -and $_.VoiceInfo.Culture.TwoLetterISOLanguageName -eq $env:BAREED_LANGUAGE } | Select-Object -First 1
if (!$v) { exit 2 }
$s.SelectVoice($v.VoiceInfo.Name)
$s.Rate=[int]$env:BAREED_RATE
$reader=[IO.StreamReader]::new([Console]::OpenStandardInput())
$t=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($reader.ReadLine()))
$p=$s.SpeakAsync($t)
$read=$reader.ReadLineAsync()
while (!$p.IsCompleted) {
 if ($read.IsCompleted) {
  $action=$read.Result
  if (!$action) { break }
  if ($action -eq 'pause') { $s.Pause() } else { $s.Resume() }
  $read=$reader.ReadLineAsync()
 }
 Start-Sleep -Milliseconds 60
}
$s.Dispose()
"#]).env("BAREED_LANGUAGE",if arabic{"ar"}else{"en"}).env("BAREED_RATE",(speed*2).to_string());
    cmd
}

#[cfg(target_os = "macos")]
fn engine(arabic: bool, speed: i32) -> Command {
    let mut cmd = Command::new("/usr/bin/say");
    cmd.args([
        "-v",
        if arabic { "Maged" } else { "Samantha" },
        "-r",
        &(175 + speed * 35).to_string(),
    ]);
    cmd
}

#[cfg(not(any(windows, target_os = "macos")))]
fn engine(arabic: bool, speed: i32) -> Command {
    let mut cmd = Command::new("/usr/bin/espeak-ng");
    cmd.args([
        "--stdin",
        "-v",
        if arabic { "ar" } else { "en" },
        "-s",
        &(175 + speed * 35).to_string(),
    ]);
    cmd
}

impl Local {
    fn start(text: String, arabic: bool, speed: i32) -> io::Result<Self> {
        let mut child = Self(
            engine(arabic, speed)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let mut input = child.0.stdin.take().unwrap();
        #[cfg(windows)]
        {
            use base64::Engine;
            writeln!(
                input,
                "{}",
                base64::engine::general_purpose::STANDARD.encode(text)
            )?;
            child.0.stdin = Some(input);
        }
        #[cfg(not(windows))]
        std::thread::spawn(move || {
            let _ = input.write_all(text.as_bytes());
        });
        Ok(child)
    }
}
impl Engine for Local {
    fn finished(&mut self) -> io::Result<bool> {
        match self.0.try_wait()? {
            Some(status) if !status.success() => Err(io::Error::other("speech")),
            status => Ok(status.is_some()),
        }
    }
    fn control(&mut self, control: Control) -> io::Result<()> {
        #[cfg(windows)]
        return writeln!(
            self.0.stdin.as_mut().unwrap(),
            "{}",
            if control == Control::Pause {
                "pause"
            } else {
                "resume"
            }
        );
        #[cfg(not(windows))]
        {
            let signal = if control == Control::Pause {
                "-STOP"
            } else {
                "-CONT"
            };
            if Command::new("/bin/kill")
                .args([signal, &self.0.id().to_string()])
                .status()?
                .success()
            {
                Ok(())
            } else {
                Err(io::Error::other("speech"))
            }
        }
    }
}

pub(super) fn start(
    text: String,
    arabic: bool,
    speed: i32,
    done: impl FnOnce(bool) + Send + 'static,
) -> Sender<Control> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        done(
            Local::start(text, arabic, speed)
                .and_then(|mut engine| playback(&mut engine, rx))
                .is_ok(),
        )
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_are_ordered_and_disconnect_stops_playback() {
        #[derive(Default)]
        struct Fake(Vec<Control>);
        impl Engine for Fake {
            fn finished(&mut self) -> io::Result<bool> {
                Ok(false)
            }
            fn control(&mut self, c: Control) -> io::Result<()> {
                self.0.push(c);
                Ok(())
            }
        }
        for stop in [true, false] {
            let (tx, rx) = mpsc::channel();
            tx.send(Control::Pause).unwrap();
            tx.send(Control::Resume).unwrap();
            if stop {
                tx.send(Control::Stop).unwrap()
            }
            drop(tx);
            let mut fake = Fake::default();
            playback(&mut fake, rx).unwrap();
            assert_eq!(fake.0, [Control::Pause, Control::Resume]);
        }
    }
}
