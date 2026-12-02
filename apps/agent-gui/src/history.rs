use opencode_kit::model::{Assistant, Message, Part, ToolStatus};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};

use crate::host::Thread;
use crate::protocol::Harness;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub struct History {
    db: Connection,
    _lock: File,
    pub root: PathBuf,
}

impl History {
    pub fn open(project: &Path) -> Result<Self> {
        let dirs =
            rune::dirs::AppDirs::new("rune-agent-gui").ok_or("Unable to resolve data directory")?;
        let workspace = Sha256::digest(project.as_os_str().as_encoded_bytes());
        let root = dirs.data().join(format!("{workspace:x}"));
        std::fs::create_dir_all(&root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("workspace.lock"))?;
        lock.try_lock()
            .map_err(|e| format!("Could not claim the workspace history: {e}"))?;
        let db = Connection::open(root.join("threads.sqlite"))?;
        db.execute_batch("PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS threads (id TEXT PRIMARY KEY, harness TEXT NOT NULL, native TEXT);
            CREATE TABLE IF NOT EXISTS handoffs(thread TEXT PRIMARY KEY REFERENCES threads(id));
            CREATE TABLE IF NOT EXISTS turns (id TEXT PRIMARY KEY, thread TEXT NOT NULL REFERENCES threads(id), prompt TEXT NOT NULL, reply TEXT);")?;
        Ok(Self {
            db,
            _lock: lock,
            root,
        })
    }

    pub fn load(&self) -> Result<Vec<Thread>> {
        let mut query = self
            .db
            .prepare("SELECT id,harness,native,EXISTS(SELECT 1 FROM handoffs WHERE thread=threads.id) FROM threads ORDER BY rowid")?;
        let rows = query.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })?;
        let mut threads = Vec::new();
        for row in rows {
            let (id, label, native, handoff) = row?;
            let Some(&harness) = Harness::ALL.iter().find(|h| h.label() == label) else {
                continue;
            };
            let mut thread = Thread::new(harness, id);
            thread.native = native;
            thread.handoff = handoff;
            let mut turns = self
                .db
                .prepare("SELECT id,prompt,reply FROM turns WHERE thread=? ORDER BY rowid")?;
            let rows = turns.query_map([&thread.transcript.session], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            for row in rows {
                let (id, text, reply) = row?;
                let mut assistant = Assistant {
                    id: format!("{id}-reply"),
                    ..Assistant::default()
                };
                if let Some(reply) = reply {
                    let data: Value = serde_json::from_str(&reply)?;
                    assistant.agent = data["harness"].as_str().map(str::to_owned);
                    assistant.error = data["error"].as_str().map(str::to_owned);
                    assistant.completed = data["completed"].as_i64();
                    assistant.created = data["created"].as_i64().unwrap_or_default();
                    if let Some(parts) = data["parts"].as_array() {
                        assistant.parts = parts.iter().filter_map(decode).collect();
                    }
                } else {
                    assistant.error = Some("This turn was interrupted. Check the workspace before starting another thread.".into());
                    assistant.completed = Some(crate::host::now_ms());
                    thread.state = crate::host::TurnState::Interrupted;
                }
                thread.transcript.messages.push(Message::User { id, text });
                thread
                    .transcript
                    .messages
                    .push(Message::Assistant(assistant));
            }
            threads.push(thread);
        }
        Ok(threads)
    }

    pub fn start(&mut self, thread: &Thread, id: &str, prompt: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO threads(id,harness) VALUES (?,?)",
            params![thread.transcript.session, thread.harness.label()],
        )?;
        tx.execute(
            "INSERT INTO turns(id,thread,prompt) VALUES (?,?,?)",
            params![id, thread.transcript.session, prompt],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn handoff(&mut self, thread: &str, harness: Harness) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE threads SET native=NULL,harness=? WHERE id=?",
            params![harness.label(), thread],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO handoffs(thread) VALUES (?)",
            [thread],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn bind(&self, thread: &str, native: &str) -> Result<()> {
        self.db.execute(
            "UPDATE threads SET native=? WHERE id=?",
            params![native, thread],
        )?;
        Ok(())
    }
    pub fn finish(&mut self, id: &str, reply: &Assistant) -> Result<()> {
        let data = json!({"harness":reply.agent,"created":reply.created,"completed":reply.completed,"error":reply.error,
            "parts":reply.parts.iter().map(encode).collect::<Vec<_>>()});
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE turns SET reply=? WHERE id=?",
            params![data.to_string(), id],
        )?;
        if reply.error.is_none() {
            tx.execute(
                "DELETE FROM handoffs WHERE thread=(SELECT thread FROM turns WHERE id=?)",
                [id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn encode(p: &Part) -> Value {
    match p {
        Part::Text { text } => json!({"type":"text","text":text}),
        Part::Reasoning {
            text,
            started,
            completed,
        } => json!({"type":"reasoning","text":text,"started":started,"completed":completed}),
        Part::Tool {
            id,
            name,
            title,
            status,
            input,
            metadata,
            ..
        } => json!({"type":"tool","id":id,"name":name,"title":title,
            "status":match status { ToolStatus::Completed=>"complete",ToolStatus::Error=>"error",ToolStatus::Pending=>"pending",ToolStatus::Running=>"running" },"input":input,"metadata":metadata}),
    }
}

fn decode(data: &Value) -> Option<Part> {
    Some(match data["type"].as_str()? {
        "text" => Part::Text {
            text: data["text"].as_str()?.into(),
        },
        "reasoning" => Part::Reasoning {
            text: data["text"].as_str()?.into(),
            started: data["started"].as_i64()?,
            completed: data["completed"].as_i64(),
        },
        "tool" => Part::Tool {
            id: data["id"].as_str()?.into(),
            name: data["name"].as_str()?.into(),
            title: data["title"].as_str()?.into(),
            status: match data["status"].as_str()? {
                "complete" => ToolStatus::Completed,
                "error" => ToolStatus::Error,
                "pending" => ToolStatus::Pending,
                _ => ToolStatus::Running,
            },
            input: data["input"].clone(),
            metadata: data["metadata"].clone(),
            files: Vec::new(),
        },
        _ => return None,
    })
}

/// Carry only the conversation the user can review. Harness-private reasoning and credentials
/// remain in the original runtime. The user's next instruction is separate from the history.
pub fn handoff_prompt(
    transcript: &opencode_kit::model::Transcript,
    prompt: &str,
) -> std::result::Result<String, String> {
    const LIMIT: u64 = 512 * 1024;
    use std::io::Write;
    let mut context = Vec::new();
    for message in &transcript.messages {
        let entry = match message {
            Message::User { text, .. } => json!({"role":"user","text":text}),
            Message::Assistant(reply) => {
                json!({"role":"assistant","harness":reply.agent,"error":reply.error,
                "parts":reply.parts.iter().filter(|p| !matches!(p,Part::Reasoning{..})).map(encode).collect::<Vec<_>>() })
            }
            _ => continue,
        };
        serde_json::to_writer(&mut context, &entry).map_err(|e| e.to_string())?;
        context.write_all(b"\n").map_err(|e| e.to_string())?;
        if context.len() as u64 > LIMIT {
            return Err("This conversation exceeds the handoff limit of 512 KiB. Start a new thread and share a shorter summary.".into());
        }
    }
    Ok(format!(
        "Conversation handed off by the user, in chronological order (JSON lines):\n{}\nCurrent user message:\n{prompt}",
        String::from_utf8(context).map_err(|e| e.to_string())?
    ))
}
