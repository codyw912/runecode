use crossbeam_channel::{Receiver, Sender, bounded};
use opencode_kit::model::Part;
use rune::Waker;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin},
    time::Duration,
};

#[derive(Clone, Copy, PartialEq)]
pub enum Harness {
    Nanocode,
    Codex,
    Claude,
    Pi,
    Antigravity,
    OhMyPi,
    Fx,
}
impl Harness {
    pub const ALL: &[Self] = &[
        Self::Nanocode,
        Self::Codex,
        Self::Claude,
        Self::Pi,
        Self::Antigravity,
        Self::OhMyPi,
        Self::Fx,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Nanocode => "nanocode",
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Pi => "Pi",
            Self::Antigravity => "Antigravity",
            Self::OhMyPi => "Oh My Pi",
            Self::Fx => "fx",
        }
    }
}

pub enum Command {
    Prompt(String),
    Cancel,
    Answer(Value, String),
}
pub enum Event {
    Bound(String),
    Reasoning(String),
    Text(String),
    Tool(Part),
    Choose(Value, String, Vec<(String, String)>),
    Done,
    Error(String),
    Disconnected(String),
}

#[derive(Clone)]
pub struct Output {
    sender: Sender<Event>,
    wake: Waker,
}
impl Output {
    pub fn emit(&self, event: Event) -> Result<(), String> {
        self.sender
            .send(event)
            .map_err(|_| "Window closed".to_owned())?;
        (self.wake)();
        Ok(())
    }
}

pub struct Session {
    commands: Sender<Command>,
    pub events: Receiver<Event>,
}
impl Session {
    pub fn start(
        harness: Harness,
        cwd: PathBuf,
        resume: Option<String>,
        root: PathBuf,
        wake: Waker,
    ) -> Result<Self, String> {
        let (commands, input) = bounded(8);
        let (sender, events) = bounded(128);
        std::thread::Builder::new()
            .name(harness.label().into())
            .spawn(move || {
                let output = Output { sender, wake };
                let run = match harness {
                    Harness::Nanocode => crate::nano::run(&cwd, &root, resume, input, &output),
                    Harness::Codex | Harness::Claude | Harness::Pi => {
                        crate::agents::run(harness, &cwd, resume, input, &output)
                    }
                    _ => crate::acp::run(harness, &cwd, resume, input, &output),
                };
                if let Err(error) = run {
                    let _ = output.emit(Event::Disconnected(error));
                }
                (output.wake)();
            })
            .map_err(|error| error.to_string())?;
        Ok(Self { commands, events })
    }
    pub fn command(&self, message: Command) -> Result<(), String> {
        self.commands
            .try_send(message)
            .map_err(|error| error.to_string())
    }
}

pub(crate) fn background(program: &str) -> std::process::Command {
    let command = std::process::Command::new(program);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    command
}

pub(crate) struct AgentProcess(pub Child);
impl Drop for AgentProcess {
    fn drop(&mut self) {
        // The caller has dropped stdin. Give SDK adapters time to shut down their own child.
        for _ in 0..20 {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn send(pipe: &mut ChildStdin, value: Value) -> Result<(), String> {
    serde_json::to_writer(&mut *pipe, &value).map_err(|e| e.to_string())?;
    pipe.write_all(b"\n")
        .and_then(|()| pipe.flush())
        .map_err(|e| e.to_string())
}

pub(crate) fn read_frames(stream: impl std::io::Read, sender: Sender<Result<Value, String>>) {
    const MAX_FRAME: u64 = 8 * 1024 * 1024;
    use std::io::Read;
    let mut stream = BufReader::new(stream);
    loop {
        let mut bytes = Vec::new();
        let frame = match stream
            .by_ref()
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut bytes)
        {
            Ok(0) => break,
            Ok(len) if len as u64 <= MAX_FRAME => {
                serde_json::from_slice(&bytes).map_err(|e| e.to_string())
            }
            Ok(_) => Err("Harness message exceeded 8 MiB".into()),
            Err(e) => Err(e.to_string()),
        };
        let stop = frame.is_err();
        if sender.send(frame).is_err() || stop {
            break;
        }
    }
}
