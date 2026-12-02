use crate::protocol::{Command, Event, Output};
use cap_std::fs::Dir;
use crossbeam_channel::{Receiver, TryRecvError};
use nanocode::{
    Agent, AgentEvents, Claude, ClaudeClient, ClaudeModel, FunctionHandler, FunctionTool,
    HostFuture, Nanocode, Tools, agent::events::AgentEventKind,
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const FILE_BYTES: usize = 64 * 1024;

struct Workspace {
    dir: Dir,
    output: Output,
    seq: AtomicU64,
    approval: Mutex<Option<(Value, crossbeam_channel::Sender<bool>)>>,
}

impl FunctionHandler for Workspace {
    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
        _: nanocode::backend::ToolContext<'a>,
    ) -> HostFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let path = input["path"]
                .as_str()
                .ok_or("Expected relative file path")?;
            if name == "read_file" {
                if !self
                    .dir
                    .metadata(path)
                    .map_err(|e| e.to_string())?
                    .is_file()
                {
                    return Err("Expected a regular file".into());
                }
                let mut data = Vec::new();
                self.dir
                    .open(path)
                    .map_err(|e| e.to_string())?
                    .take(FILE_BYTES as u64 + 1)
                    .read_to_end(&mut data)
                    .map_err(|e| e.to_string())?;
                if data.len() > FILE_BYTES {
                    return Err("File exceeds 64 KiB".into());
                }
                return String::from_utf8(data)
                    .map(Value::String)
                    .map_err(|e| e.to_string());
            }
            if name != "write_file" {
                return Err("Unknown tool".into());
            }
            let content = input["content"].as_str().ok_or("Expected file content")?;
            if content.len() > FILE_BYTES {
                return Err("File exceeds 64 KiB".into());
            }
            let id = json!(self.seq.fetch_add(1, Ordering::Relaxed));
            let (sender, receiver) = crossbeam_channel::bounded(1);
            {
                let mut approval = self.approval.lock().map_err(|_| "Approval unavailable")?;
                if approval.is_some() {
                    return Err("Another tool is awaiting approval".into());
                }
                *approval = Some((id.clone(), sender));
            }
            self.output.emit(Event::Choose(
                id.clone(),
                format!("Replace {path} with the following content?\n{content}"),
                vec![
                    ("deny".into(), "Deny".into()),
                    ("allow".into(), "Write file".into()),
                ],
            ))?;
            loop {
                match receiver.try_recv() {
                    Ok(true) => break,
                    Ok(false) | Err(TryRecvError::Disconnected) => {
                        return Err("File write denied".into());
                    }
                    Err(TryRecvError::Empty) => {
                        nanocode_executor::sleep(Duration::from_millis(25)).await
                    }
                }
            }
            self.replace(Path::new(path), content)
                .map_err(|e| e.to_string())?;
            Ok(json!({"written":path}))
        })
    }
}

impl Workspace {
    fn replace(&self, path: &Path, content: &str) -> std::io::Result<()> {
        let parent = self.dir.open_dir(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        let target = path
            .file_name()
            .ok_or_else(|| std::io::Error::other("Expected a file name"))?;
        let permissions = match parent.symlink_metadata(target) {
            Ok(meta) if meta.is_file() => Some(meta.permissions()),
            Ok(_) => return Err(std::io::Error::other("Expected a regular file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let tmp = format!(".rune-{}.tmp", opencode_kit::client::message_id());
        let mut file = parent.open_with(
            &tmp,
            cap_std::fs::OpenOptions::new().create_new(true).write(true),
        )?;
        let written = (|| {
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            file.write_all(content.as_bytes())?;
            file.sync_all()
        })();
        drop(file);
        let result = written.and_then(|()| parent.rename(&tmp, &parent, target));
        if result.is_err() {
            let _ = parent.remove_file(&tmp);
        }
        result
    }
    fn answer(&self, id: &Value, allow: bool) {
        if let Ok(mut pending) = self.approval.lock()
            && pending.as_ref().is_some_and(|(key, _)| key == id)
            && let Some((_, sender)) = pending.take()
        {
            let _ = sender.send(allow);
        }
    }
    fn clear(&self) {
        if let Ok(mut pending) = self.approval.lock() {
            pending.take();
        }
    }
}

pub fn run(
    cwd: &Path,
    root: &Path,
    resume: Option<String>,
    commands: Receiver<Command>,
    output: &Output,
) -> std::result::Result<(), String> {
    let workspace = Arc::new(Workspace {
        dir: Dir::open_ambient_dir(cwd, cap_std::ambient_authority()).map_err(|e| e.to_string())?,
        output: output.clone(),
        seq: AtomicU64::new(1),
        approval: Mutex::new(None),
    });
    nanocode_executor::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(session(workspace, cwd, root, resume, commands, output))
        .map_err(|e| e.to_string())
}

async fn session(
    workspace: Arc<Workspace>,
    cwd: &Path,
    root: &Path,
    resume: Option<String>,
    commands: Receiver<Command>,
    output: &Output,
) -> Result<()> {
    let path = json!({"type":"string"});
    let tools = Tools::builder().without_defaults()
        .tool(FunctionTool::new("read_file", "Read a UTF-8 file in the project",
            json!({"type":"object","properties":{"path":path},"required":["path"]}), workspace.clone()))
        .tool(FunctionTool::new("write_file", "Replace a UTF-8 file in the project after user approval",
            json!({"type":"object","properties":{"path":path,"content":{"type":"string"}},"required":["path","content"]}), workspace.clone())).build()?;
    let claude_key = std::env::var("ANTHROPIC_API_KEY").ok();
    let openai_key = std::env::var("OPENAI_API_KEY").ok();
    if claude_key.is_none() && openai_key.is_none() {
        return Err("Set ANTHROPIC_API_KEY or OPENAI_API_KEY to use nanocode".into());
    }
    let fallback = if claude_key.is_some() {
        "claude"
    } else {
        "codex"
    };
    let family = std::env::var("NANOCODE_HARNESS").unwrap_or_else(|_| fallback.into());
    let model: nanocode::ModelSelection = match std::env::var("NANOCODE_MODEL") {
        Ok(name) => name.parse()?,
        Err(_) if family == "claude" => ClaudeModel::Haiku55.into(),
        Err(_) if family == "codex" => nanocode::Model::Luna.into(),
        _ => return Err("Expected NANOCODE_HARNESS=claude or codex".into()),
    };
    let base = std::env::var("NANOCODE_ANTHROPIC_BASE_URL")
        .unwrap_or_else(|_| "https://api.anthropic.com/v1".into());
    let store =
        nanocode::session_store(nanocode::JsonlStore::open_async(root.join("nanocode")).await?)?;
    let mut builder = Nanocode::builder()
        .workspace(cwd)
        .durability(store)
        .tools(tools)
        .without_cua()
        .runner_management(false);
    if let Some(key) = claude_key {
        builder = builder.claude(ClaudeClient::with_api_key(
            format!("{}/messages", base.trim_end_matches('/')),
            key,
        ));
    }
    if let Some(key) = openai_key {
        let mut openai = nanocode::OpenAi::builder(key);
        if let Ok(base) = std::env::var("NANOCODE_OPENAI_BASE_URL") {
            openai = openai
                .api_base_url(base.trim_end_matches('/'))
                .transport(nanocode::oai::transport::ResponsesTransport::Https)
                .websocket_warmup(false);
        }
        builder = builder.openai(openai.build()?);
    }
    let runtime = builder.build_async().await?;
    let run: Result<()> = async {
        let (agent, mut events) = if let Some(id) = resume {
            runtime.open_session(&id).await?
        } else if let Some(model) = model.as_claude() {
            runtime
                .spawn()
                .backend::<Claude>()
                .model(model)
                .build()
                .await?
        } else if let Some(model) = model.as_codex() {
            runtime
                .spawn()
                .backend::<nanocode::Codex>()
                .model(model)
                .build()
                .await?
        } else {
            return Err("Select a nanocode Claude or Codex model".into());
        };
        output.emit(Event::Bound(agent.session_id().into()))?;
        while let Ok(command) = commands.recv() {
            if let Command::Prompt(text) = command {
                let error = turn(&agent, &mut events, text, &commands, &workspace, output).await?;
                agent.flush().await?;
                workspace.clear();
                output.emit(error.map_or(Event::Done, Event::Error))?;
            }
        }
        Ok(())
    }
    .await;
    workspace.clear();
    let shutdown = runtime.shutdown().await;
    run?;
    shutdown?;
    Ok(())
}

async fn turn(
    agent: &Agent,
    events: &mut AgentEvents,
    prompt: String,
    commands: &Receiver<Command>,
    workspace: &Workspace,
    output: &Output,
) -> Result<Option<String>> {
    let mut result = std::pin::pin!(agent.prompt(prompt).await?.result());
    let mut streamed = false;
    let mut cancelled = false;
    let finish = loop {
        match commands.try_recv() {
            Ok(Command::Answer(id, answer)) => workspace.answer(&id, answer == "allow"),
            Ok(Command::Cancel) | Err(TryRecvError::Disconnected) if !cancelled => {
                cancelled = true;
                workspace.clear();
                agent.cancel_active_turn().await?;
            }
            _ => {}
        }
        nanocode_sync::select! {
            Some(event) = events.recv() => {
                streamed |= project(event.kind,event.payload.get(),output)?;
            },
            done = &mut result => break done,
            _ = nanocode_executor::sleep(Duration::from_millis(25)) => {},
        }
    };
    while let Some(event) = events.try_recv() {
        streamed |= project(event.kind, event.payload.get(), output)?;
    }
    if cancelled {
        return Ok(Some("Turn cancelled".into()));
    }
    let result = match finish {
        Ok(done) => done,
        Err(error) => return Ok(Some(error.to_string())),
    };
    if !streamed {
        output.emit(Event::Text(result.final_message().into()))?;
    }
    Ok(None)
}

fn project(kind: AgentEventKind, raw: &str, output: &Output) -> Result<bool> {
    use opencode_kit::model::{Part, ToolStatus};
    if !matches!(
        kind,
        AgentEventKind::AssistantDelta
            | AgentEventKind::ReasoningSummaryDelta
            | AgentEventKind::ToolCall
            | AgentEventKind::ToolResult
    ) {
        return Ok(false);
    }
    let data: Value = serde_json::from_str(raw)?;
    let text = data["text"].as_str().unwrap_or_default();
    match kind {
        AgentEventKind::AssistantDelta => {
            output.emit(Event::Text(text.into()))?;
            return Ok(!text.is_empty());
        }
        AgentEventKind::ReasoningSummaryDelta => output.emit(Event::Reasoning(text.into()))?,
        _ => {
            let id = data["call_id"]
                .as_str()
                .ok_or("Missing nanocode tool call ID")?;
            let name = data["tool"].as_str().unwrap_or("tool");
            let status = if kind == AgentEventKind::ToolCall {
                ToolStatus::Running
            } else if data["status"] == "completed" {
                ToolStatus::Completed
            } else {
                ToolStatus::Error
            };
            output.emit(Event::Tool(Part::Tool {
                id: id.into(),
                name: name.into(),
                title: name.into(),
                input: data["arguments"].clone(),
                status,
                metadata: json!({"output":data["result"].to_string()}),
                files: Vec::new(),
            }))?;
        }
    }
    Ok(false)
}
