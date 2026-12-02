use crate::protocol::{AgentProcess, Command, Event, Harness, Output, read_frames, send};
use crossbeam_channel::{Receiver, bounded, select};
use opencode_kit::model::{Part, ToolStatus};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::{ChildStdin, Stdio},
    time::{Duration, Instant},
};

const INITIALIZE: u64 = 1;
const OPEN: u64 = 2;
enum Phase {
    Initializing,
    Opening,
    Idle,
    Prompting { id: u64, permission: Option<Value> },
    Cancelling { id: u64 },
}
struct Client<'a> {
    pipe: ChildStdin,
    cwd: &'a Path,
    output: &'a Output,
    phase: Phase,
    session: Option<String>,
    queued: Option<String>,
    deadline: Option<Instant>,
    next_id: u64,
}

pub fn run(
    harness: Harness,
    cwd: &Path,
    resume: Option<String>,
    commands: Receiver<Command>,
    output: &Output,
) -> Result<(), String> {
    let name = match harness {
        Harness::Antigravity => "agy",
        Harness::OhMyPi => "omp",
        Harness::Fx => "fx",
        _ => unreachable!(),
    };
    let mut child = AgentProcess(
        crate::protocol::background(name)
            .arg("acp")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start {name} acp: {e}"))?,
    );
    let pipe = child.0.stdin.take().ok_or("Missing harness input")?;
    let stdout = child.0.stdout.take().ok_or("Missing harness output")?;
    let (sender, frames) = bounded(64);
    std::thread::spawn(move || read_frames(stdout, sender));
    let mut client = Client {
        pipe,
        cwd,
        output,
        phase: Phase::Initializing,
        session: resume,
        queued: None,
        next_id: OPEN + 1,
        deadline: Some(Instant::now() + Duration::from_secs(45)),
    };
    client.rpc(INITIALIZE,"initialize",json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"rune-agent-gui","version":env!("CARGO_PKG_VERSION")}}))?;
    loop {
        if client.deadline.is_some_and(|at| Instant::now() >= at) {
            return Err("Harness timed out during startup or cancellation".into());
        }
        select! {
            recv(commands) -> cmd => match cmd {Ok(cmd)=>client.command(cmd)?, Err(_)=>return Ok(())},
            recv(frames) -> frame => client.frame(frame.map_err(|_|format!("{name} closed its output"))??)?,
            default(Duration::from_millis(250)) => {}
        }
    }
}

impl Client<'_> {
    fn rpc(&mut self, id: u64, method: &str, params: Value) -> Result<(), String> {
        send(
            &mut self.pipe,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
    }
    fn command(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Prompt(prompt) => match self.phase {
                Phase::Initializing | Phase::Opening if self.queued.is_none() => {
                    self.queued = Some(prompt);
                    Ok(())
                }
                Phase::Idle => self.prompt(prompt),
                _ => Err("Cannot start overlapping ACP turns".into()),
            },
            Command::Cancel => match self.phase {
                Phase::Prompting { id, .. } => {
                    self.phase = Phase::Cancelling { id };
                    self.deadline = Some(Instant::now() + Duration::from_secs(10));
                    send(
                        &mut self.pipe,
                        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}}),
                    )
                }
                Phase::Opening | Phase::Initializing if self.queued.take().is_some() => {
                    self.output.emit(Event::Error("Turn cancelled".into()))
                }
                _ => Ok(()),
            },
            Command::Answer(id, choice) => {
                if let Phase::Prompting { permission, .. } = &mut self.phase
                    && permission.as_ref() == Some(&id)
                {
                    *permission = None;
                    send(
                        &mut self.pipe,
                        json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":choice}}}),
                    )?;
                }
                Ok(())
            }
        }
    }
    fn prompt(&mut self, text: String) -> Result<(), String> {
        let id = self.next_id;
        self.next_id += 1;
        self.rpc(
            id,
            "session/prompt",
            json!({"sessionId":self.session,"prompt":[{"type":"text","text":text}]}),
        )?;
        self.phase = Phase::Prompting {
            id,
            permission: None,
        };
        Ok(())
    }
    fn frame(&mut self, f: Value) -> Result<(), String> {
        let id = &f["id"];
        let p = &f["params"];
        match f["method"].as_str() {
            Some("session/update")
                if p["sessionId"].as_str() == self.session.as_deref()
                    && matches!(
                        self.phase,
                        Phase::Prompting { .. } | Phase::Cancelling { .. }
                    ) =>
            {
                update(&p["update"], self.output)
            }
            Some("session/request_permission") => self.permission(id, p),
            Some(_) if !id.is_null() => send(
                &mut self.pipe,
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported client method"}}),
            ),
            Some(_) => Ok(()),
            None if !f["error"].is_null() => Err(f["error"].to_string()),
            None => self.response(id, &f["result"]),
        }
    }
    fn response(&mut self, id: &Value, result: &Value) -> Result<(), String> {
        match self.phase {
            Phase::Initializing if id.as_u64() == Some(INITIALIZE) => {
                if result["protocolVersion"] != 1 {
                    return Err("Unsupported ACP version".into());
                }
                let mut params = json!({"cwd":self.cwd,"mcpServers":[]});
                let method = if let Some(session) = &self.session {
                    params["sessionId"] = json!(session);
                    let caps = &result["agentCapabilities"];
                    if caps["sessionCapabilities"]["resume"].is_object() {
                        "session/resume"
                    } else if caps["loadSession"] == true {
                        "session/load"
                    } else {
                        return Err(
                            "Harness cannot reopen this session. Start a new thread.".into()
                        );
                    }
                } else {
                    "session/new"
                };
                self.rpc(OPEN, method, params)?;
                self.phase = Phase::Opening;
            }
            Phase::Opening if id.as_u64() == Some(OPEN) => {
                let session = self
                    .session
                    .as_deref()
                    .or(result["sessionId"].as_str())
                    .ok_or("Missing ACP session ID")?
                    .to_owned();
                self.output.emit(Event::Bound(session.clone()))?;
                self.session = Some(session);
                self.phase = Phase::Idle;
                self.deadline = None;
                if let Some(prompt) = self.queued.take() {
                    self.prompt(prompt)?;
                }
            }
            Phase::Prompting { id: turn, .. } | Phase::Cancelling { id: turn }
                if id.as_u64() == Some(turn) =>
            {
                self.phase = Phase::Idle;
                self.deadline = None;
                self.output.emit(if result["stopReason"] == "cancelled" {
                    Event::Error("Turn cancelled".into())
                } else {
                    Event::Done
                })?;
            }
            _ => {}
        }
        Ok(())
    }
    fn permission(&mut self, id: &Value, p: &Value) -> Result<(), String> {
        let choices: Vec<_> = p["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| {
                Some((
                    o["optionId"].as_str()?.to_owned(),
                    o["name"].as_str()?.to_owned(),
                ))
            })
            .collect();
        if let Phase::Prompting { permission, .. } = &mut self.phase
            && permission.is_none()
            && !choices.is_empty()
            && p["sessionId"].as_str() == self.session.as_deref()
        {
            *permission = Some(id.clone());
            let call = &p["toolCall"];
            let mut title = call["title"]
                .as_str()
                .unwrap_or("Tool permission")
                .to_owned();
            if !call["rawInput"].is_null() {
                title.push('\n');
                title.push_str(&call["rawInput"].to_string());
            }
            self.output.emit(Event::Choose(id.clone(), title, choices))
        } else {
            send(
                &mut self.pipe,
                json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}}),
            )
        }
    }
}
fn update(update: &Value, out: &Output) -> Result<(), String> {
    match update["sessionUpdate"].as_str() {
        Some("agent_thought_chunk") if update["content"]["type"] == "text" => {
            if let Some(text) = update["content"]["text"].as_str() {
                out.emit(Event::Reasoning(text.into()))?;
            }
        }
        Some("agent_message_chunk") if update["content"]["type"] == "text" => {
            if let Some(text) = update["content"]["text"].as_str() {
                out.emit(Event::Text(text.into()))?;
            }
        }
        Some("tool_call" | "tool_call_update") => {
            let Some(id) = update["toolCallId"].as_str() else {
                return Ok(());
            };
            let status = match update["status"].as_str() {
                Some("failed") => ToolStatus::Error,
                Some("completed") => ToolStatus::Completed,
                Some("in_progress") => ToolStatus::Running,
                _ => ToolStatus::Pending,
            };
            let text = if let Some(raw) = update.get("rawOutput") {
                raw.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| raw.to_string())
            } else {
                update["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["content"]["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            out.emit(Event::Tool(Part::Tool {
                id: id.into(),
                name: update["kind"].as_str().unwrap_or("tool").into(),
                status,
                title: update["title"].as_str().unwrap_or(id).into(),
                input: update["rawInput"].clone(),
                files: vec![],
                metadata: json!({"output":text, "content":update["content"]}),
            }))?;
        }
        _ => {}
    }
    Ok(())
}
