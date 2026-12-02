use crossbeam_channel::{Receiver, bounded, select};
use opencode_kit::model::{Part, ToolStatus};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

use crate::protocol::{AgentProcess, Command, Event, Harness, Output, read_frames, send};

fn launch(harness: Harness, cwd: &Path, resume: Option<&str>) -> Result<AgentProcess, String> {
    let mut cmd = match harness {
        Harness::Codex => {
            let mut cmd = crate::protocol::background("codex");
            cmd.arg("app-server");
            cmd
        }
        Harness::Claude => {
            let adapters = crate::adapters::directory().map_err(|e| e.to_string())?;
            if !adapters
                .join("node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs")
                .is_file()
            {
                return Err(format!(
                    "Install the Claude Agent SDK with npm ci --omit=optional in {}",
                    adapters.display()
                ));
            }
            let mut cmd = crate::protocol::background("node");
            cmd.arg(adapters.join("claude.mjs"));
            if let Some(id) = resume {
                cmd.arg(id);
            }
            cmd
        }
        Harness::Pi => {
            let adapters = crate::adapters::directory().map_err(|e| e.to_string())?;
            if !adapters.join("pi-permission.ts").is_file() {
                return Err(format!(
                    "Missing Rune’s Pi approval extension in {}",
                    adapters.display()
                ));
            }
            let mut cmd = crate::protocol::background("pi");
            cmd.args(["--mode", "rpc", "--extension"])
                .arg(adapters.join("pi-permission.ts"));
            if let Some(file) = resume {
                cmd.args(["--session", file]);
            }
            cmd
        }
        _ => unreachable!(),
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map(AgentProcess)
        .map_err(|e| format!("Could not start {}: {e}", harness.label()))
}

pub fn run(
    harness: Harness,
    cwd: &Path,
    resume: Option<String>,
    commands: Receiver<Command>,
    output: &Output,
) -> Result<(), String> {
    let mut child = launch(harness, cwd, resume.as_deref())?;
    let mut pipe = child.0.stdin.take().ok_or("Missing agent input")?;
    let stdout = child.0.stdout.take().ok_or("Missing agent output")?;
    let (sender, frames) = bounded(64);
    std::thread::spawn(move || read_frames(stdout, sender));
    let mut state = Connection {
        harness,
        cwd,
        output,
        resume,
        thread: None,
        turn: None,
        prompt: None,
        cancel: false,
        pi_error: None,
        pending: None,
        deadline: None,
    };
    if harness == Harness::Codex {
        send(
            &mut pipe,
            json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"rune-agent-gui","title":"Rune","version":env!("CARGO_PKG_VERSION")}}}),
        )?;
        state.deadline = Some(Instant::now() + Duration::from_secs(45));
    }
    loop {
        if state
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err("Harness did not finish startup or acknowledge cancellation".into());
        }
        let response = select! {
            recv(commands) -> cmd => match cmd {
                Err(_) => return Ok(()),
                Ok(cmd) => state.command(cmd)?,
            },
            recv(frames) -> frame => {
                let frame = frame.map_err(|_| format!("{} closed its output",harness.label()))??;
                if harness == Harness::Codex {
                    if frame["id"] == 1 && frame.get("result").is_some() {
                        send(&mut pipe, json!({"method":"initialized"}))?;
                    }
                    state.codex(&frame)?
                } else { state.local(&frame)? }
            },
            default(Duration::from_millis(200)) => None,
        };
        if let Some(response) = response {
            send(&mut pipe, response)?;
        }
    }
}

struct Connection<'a> {
    resume: Option<String>,
    harness: Harness,
    cwd: &'a Path,
    output: &'a Output,
    thread: Option<String>,
    turn: Option<String>,
    prompt: Option<String>,
    cancel: bool,
    pi_error: Option<String>,
    pending: Option<(Value, String)>,
    deadline: Option<Instant>,
}

impl Connection<'_> {
    fn command(&mut self, cmd: Command) -> Result<Option<Value>, String> {
        Ok(match cmd {
            Command::Prompt(message) => {
                self.cancel = false;
                if self.harness == Harness::Codex {
                    self.prompt = Some(message);
                    self.codex_prompt()
                } else {
                    Some(json!({"type":"prompt","message":message}))
                }
            }
            Command::Cancel => {
                if self.harness == Harness::Codex && self.prompt.take().is_some() {
                    self.output.emit(Event::Done)?;
                    return Ok(None);
                }
                self.cancel = true;
                self.deadline = Some(Instant::now() + Duration::from_secs(10));
                if self.harness == Harness::Codex {
                    self.interrupt()
                } else {
                    Some(json!({"type":"abort"}))
                }
            }
            Command::Answer(id, option) => {
                let Some((current, method)) = self.pending.as_ref() else {
                    return Ok(None);
                };
                if current != &id {
                    return Ok(None);
                }
                let result = match self.harness {
                    Harness::Codex => json!({"id":id,"result":{"decision":option}}),
                    Harness::Claude => json!({"type":"answer","id":id,"option":option}),
                    Harness::Pi if method == "confirm" => {
                        json!({"type":"extension_ui_response","id":id,"confirmed":option=="allow"})
                    }
                    Harness::Pi => json!({"type":"extension_ui_response","id":id,"value":option}),
                    _ => unreachable!(),
                };
                self.pending = None;
                Some(result)
            }
        })
    }

    fn codex_prompt(&mut self) -> Option<Value> {
        let thread = self.thread.as_ref()?;
        let text = self.prompt.take()?;
        Some(
            json!({"id":3,"method":"turn/start","params":{"threadId":thread,"input":[{"type":"text","text":text}]}}),
        )
    }
    fn interrupt(&self) -> Option<Value> {
        Some(
            json!({"id":4,"method":"turn/interrupt","params":{"threadId":self.thread.as_ref()?,"turnId":self.turn.as_ref()?}}),
        )
    }
    fn finish(&mut self, error: Option<String>) -> Result<(), String> {
        self.turn = None;
        self.pending = None;
        self.deadline = None;
        self.output.emit(error.map_or(Event::Done, Event::Error))
    }
    fn choose(
        &mut self,
        id: &Value,
        method: &str,
        title: String,
        choices: Vec<(String, String)>,
    ) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("Another approval is still pending. Session closed without approving either request.".into());
        }
        self.pending = Some((id.clone(), method.into()));
        self.output.emit(Event::Choose(id.clone(), title, choices))
    }
    fn codex(&mut self, frame: &Value) -> Result<Option<Value>, String> {
        if !frame["error"].is_null() {
            return Err(frame["error"].to_string());
        }
        let p = &frame["params"];
        let method = frame["method"].as_str().unwrap_or("");
        if frame["id"] == 1 && method.is_empty() {
            let mut params =
                json!({"cwd":self.cwd,"sandbox":"workspace-write","approvalPolicy":"untrusted"});
            let method = if let Some(id) = &self.resume {
                params["threadId"] = json!(id);
                "thread/resume"
            } else {
                "thread/start"
            };
            return Ok(Some(json!({"id":2,"method":method,"params":params})));
        }
        if frame["id"] == 2 && method.is_empty() {
            self.thread = Some(
                frame["result"]["thread"]["id"]
                    .as_str()
                    .ok_or("Missing Codex thread ID")?
                    .into(),
            );
            self.output
                .emit(Event::Bound(self.thread.clone().unwrap()))?;
            self.deadline = None;
            return Ok(self.codex_prompt());
        }
        if frame["id"] == 3 && method.is_empty() {
            self.turn = Some(
                frame["result"]["turn"]["id"]
                    .as_str()
                    .ok_or("Missing Codex turn ID")?
                    .into(),
            );
            if self.cancel {
                return Ok(self.interrupt());
            }
        }
        match method {
            "item/agentMessage/delta" => self
                .output
                .emit(Event::Text(p["delta"].as_str().unwrap_or("").into()))?,
            "turn/completed" => self.finish(match p["turn"]["status"].as_str() {
                Some("failed") => Some(p["turn"]["error"].to_string()),
                Some("interrupted") => Some("Turn cancelled".into()),
                _ => None,
            })?,
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let title = format!(
                    "{}\n{}",
                    if method.contains("commandExecution") {
                        "Run command"
                    } else {
                        "Apply file changes"
                    },
                    serde_json::to_string_pretty(p).map_err(|e| e.to_string())?
                );
                self.choose(
                    &frame["id"],
                    method,
                    title.into(),
                    vec![
                        ("decline".into(), "Deny".into()),
                        ("accept".into(), "Allow once".into()),
                    ],
                )?;
            }
            "item/started" | "item/completed" => {
                let item = &p["item"];
                if let Some(
                    kind @ ("commandExecution" | "fileChange" | "mcpToolCall" | "webSearch"),
                ) = item["type"].as_str()
                {
                    self.tool(
                        item["id"].as_str(),
                        kind,
                        item,
                        method == "item/completed",
                        item["status"] == "failed",
                        &item["aggregatedOutput"],
                    )?;
                }
            }
            "" => {}
            _ if frame.get("id").is_some() => {
                return Ok(Some(
                    json!({"id":frame["id"],"error":{"code":-32601,"message":"Unsupported client request"}}),
                ));
            }
            _ => {}
        }
        Ok(None)
    }

    fn local(&mut self, frame: &Value) -> Result<Option<Value>, String> {
        match frame["type"].as_str().unwrap_or("") {
            "message_update" if frame["assistantMessageEvent"]["type"] == "text_delta" => {
                self.output.emit(Event::Text(
                    frame["assistantMessageEvent"]["delta"]
                        .as_str()
                        .unwrap_or_default()
                        .into(),
                ))?
            }
            "text" => self.output.emit(Event::Text(
                frame["text"].as_str().unwrap_or_default().into(),
            ))?,
            "error" => self.finish(Some(
                frame["message"].as_str().unwrap_or("Agent failed").into(),
            ))?,
            "response" if frame["success"] == false => return Err(frame["error"].to_string()),
            "bound" => {
                if let Some(id) = frame["id"].as_str() {
                    self.output.emit(Event::Bound(id.into()))?;
                }
            }
            "message_end"
                if frame["message"]["role"] == "assistant"
                    && frame["message"]["stopReason"] == "error" =>
            {
                self.pi_error = Some(
                    frame["message"]["errorMessage"]
                        .as_str()
                        .unwrap_or("Pi reported a model error")
                        .into(),
                );
            }
            "agent_settled" => {
                if frame["aborted"] == true {
                    self.pi_error = Some("Turn cancelled".into());
                }
                return Ok(Some(json!({"id":"rune-state","type":"get_state"})));
            }
            "response" if frame["id"] == "rune-state" => {
                let file = frame["data"]["sessionFile"]
                    .as_str()
                    .ok_or("Pi did not return its session file")?;
                self.output.emit(Event::Bound(file.into()))?;
                let error = self.pi_error.take();
                self.finish(error)?;
            }
            "done" => self.finish(None)?,
            "approval" | "extension_ui_request" => {
                let method = frame["method"].as_str().unwrap_or("confirm");
                let title = [frame["title"].as_str(), frame["message"].as_str()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("\n");
                let choices = match method {
                    "confirm" => vec![("deny".into(), "No".into()), ("allow".into(), "Yes".into())],
                    "select" => frame["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(|s| (s.into(), s.into()))
                        .collect(),
                    "input" | "editor" => {
                        return Ok(Some(
                            json!({"type":"extension_ui_response","id":frame["id"],"cancelled":true}),
                        ));
                    }
                    _ => return Ok(None),
                };
                self.choose(&frame["id"], method, title, choices)?;
            }
            "tool_execution_start" | "tool_execution_end" => self.tool(
                frame["toolCallId"].as_str(),
                frame["toolName"].as_str().unwrap_or("tool"),
                &frame["args"],
                frame["type"] == "tool_execution_end",
                frame["isError"] == true,
                &frame["result"],
            )?,
            "tool" | "tool_result" => self.tool(
                frame["id"].as_str(),
                frame["name"].as_str().unwrap_or("tool"),
                &frame["input"],
                frame["type"] == "tool_result",
                frame["failed"] == true,
                &frame["output"],
            )?,
            _ => {}
        }
        Ok(None)
    }
    fn tool(
        &self,
        id: Option<&str>,
        name: &str,
        input: &Value,
        done: bool,
        failed: bool,
        output: &Value,
    ) -> Result<(), String> {
        let Some(id) = id else { return Ok(()) };
        let status = if failed {
            ToolStatus::Error
        } else if done {
            ToolStatus::Completed
        } else {
            ToolStatus::Running
        };
        let metadata = if output.is_null() {
            Value::Null
        } else {
            json!({"output":output.as_str().map(str::to_owned).unwrap_or_else(||output.to_string())})
        };
        self.output.emit(Event::Tool(Part::Tool {
            id: id.into(),
            name: name.into(),
            title: name.into(),
            input: input.clone(),
            status,
            metadata,
            files: vec![],
        }))
    }
}
