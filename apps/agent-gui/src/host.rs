use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use opencode_kit::model::{Assistant, Message, Part, Transcript};
use rune::{El, TextEdit, Tx, Waker};
use rune_knobs::Knobs;
use session_view::{
    TimelineHost, ViewState,
    composer::{self, ComposerHost},
    palette::Pal,
};

use crate::protocol::{Command, Event, Harness, Session};

pub struct Host {
    workspace: Result<PathBuf, String>,
    review: crate::review::Review,
    history: Option<crate::history::History>,
    storage_error: Option<String>,
    threads: Vec<Thread>,
    active: usize,
    knobs: Knobs,
    view: ViewState,
    clock: f64,
    wake: Option<Waker>,
}

type Choice = (serde_json::Value, String, Vec<(String, String)>);

pub(crate) enum TurnState {
    Idle,
    Running {
        id: String,
        approval: Option<Choice>,
    },
    Interrupted,
}
impl TurnState {
    fn running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }
    fn approval(&self) -> Option<&Choice> {
        if let Self::Running { approval, .. } = self {
            approval.as_ref()
        } else {
            None
        }
    }
}
pub(crate) struct Thread {
    pub(crate) harness: Harness,
    pub(crate) transcript: Transcript,
    pub(crate) native: Option<String>,
    pub(crate) state: TurnState,
    pub(crate) handoff: bool,
    choosing_harness: bool,
    notice: Option<String>,
    revision: u64,
    draft: TextEdit,
    session: Option<Session>,
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Host {
    pub fn new() -> Self {
        let workspace = std::env::args_os()
            .skip(1)
            .collect::<Vec<_>>()
            .windows(2)
            .find(|args| args[0] == "--project")
            .map(|args| PathBuf::from(&args[1]))
            .map_or_else(std::env::current_dir, |path| path.canonicalize())
            .and_then(|path| {
                if path.is_dir() {
                    Ok(path)
                } else {
                    Err(std::io::Error::other("Project must be a directory"))
                }
            })
            .map_err(|error| error.to_string());
        let loaded = workspace.as_ref().map_err(Clone::clone).and_then(|path| {
            let db = crate::history::History::open(path).map_err(|e| e.to_string())?;
            let threads = db.load().map_err(|e| e.to_string())?;
            Ok((db, threads))
        });
        let (history, mut threads, storage_error) = match loaded {
            Ok((db, threads)) => (Some(db), threads, None),
            Err(error) => (None, Vec::new(), Some(error)),
        };
        for &harness in Harness::ALL {
            if !threads.iter().any(|t| t.harness == harness) {
                threads.push(Thread::new(harness, opencode_kit::client::message_id()));
            }
        }
        Self {
            workspace,
            history,
            storage_error,
            review: Default::default(),
            threads,
            active: 0,
            knobs: Knobs::default(),
            view: ViewState::default(),
            clock: 0.0,
            wake: None,
        }
    }
}

impl Thread {
    pub(crate) fn new(harness: Harness, id: String) -> Self {
        Self {
            harness,
            transcript: Transcript {
                session: id,
                messages: Vec::new(),
            },
            native: None,
            state: TurnState::Idle,
            handoff: false,
            choosing_harness: false,
            notice: None,
            revision: 0,
            draft: TextEdit::new(""),
            session: None,
        }
    }
    fn event(&mut self, event: Event) {
        let Some(Message::Assistant(reply)) = self.transcript.messages.last_mut() else {
            return;
        };
        match event {
            Event::Bound(id) => self.native = Some(id),
            Event::Reasoning(chunk) => {
                if let Some(Part::Reasoning { text, .. }) = reply.parts.last_mut() {
                    text.push_str(&chunk);
                } else {
                    reply.parts.push(Part::Reasoning {
                        text: chunk,
                        started: now_ms(),
                        completed: None,
                    });
                }
            }
            Event::Text(chunk) => {
                if let Some(Part::Text { text }) = reply.parts.last_mut() {
                    text.push_str(&chunk);
                } else {
                    reply.parts.push(Part::Text { text: chunk });
                }
            }
            Event::Tool(part) => {
                if let Part::Tool { id, .. } = &part
                    && let Some(prior) = reply
                        .parts
                        .iter_mut()
                        .find(|p| matches!(p, Part::Tool { id: old, .. } if old == id))
                {
                    let tool_id = id.clone();
                    let mut updated = part;
                    if let (
                        Part::Tool {
                            name, title, input, ..
                        },
                        Part::Tool {
                            name: old_name,
                            title: old_title,
                            input: old_input,
                            ..
                        },
                    ) = (&mut updated, &*prior)
                    {
                        if name == "tool" {
                            *name = old_name.clone();
                        }
                        if title == "tool" || *title == tool_id {
                            *title = old_title.clone();
                        }
                        if input.is_null() {
                            *input = old_input.clone();
                        }
                    }
                    *prior = updated;
                } else {
                    reply.parts.push(part);
                }
            }
            Event::Choose(id, title, options) => {
                if let TurnState::Running { approval, .. } = &mut self.state {
                    *approval = Some((id, title, options));
                }
            }
            Event::Disconnected(error) => {
                if !self.state.running() {
                    return;
                }
                self.state = if self.native.is_some() {
                    TurnState::Interrupted
                } else {
                    TurnState::Idle
                };
                reply.error = Some(error);
                reply.completed = Some(now_ms());
            }
            Event::Error(error) => {
                reply.error = Some(error);
                reply.completed = Some(now_ms());
                self.state = TurnState::Idle;
            }
            Event::Done => {
                self.handoff = false;
                reply.completed = Some(now_ms());
                self.state = TurnState::Idle;
            }
        }
        self.revision += 1;
    }
}

impl TimelineHost for Host {
    fn knobs(&self) -> &Knobs {
        &self.knobs
    }
    fn clock(&self) -> f64 {
        self.clock
    }
    fn now_ms(&self) -> i64 {
        now_ms()
    }
    fn active_session_id(&self) -> Option<&str> {
        Some(&self.threads[self.active].transcript.session)
    }
    fn transcript(&self, id: &str) -> Option<&Transcript> {
        self.threads
            .iter()
            .find(|thread| thread.transcript.session == id)
            .map(|t| &t.transcript)
    }
    fn transcript_version(&self, id: &str) -> Option<u64> {
        self.threads
            .iter()
            .find(|thread| thread.transcript.session == id)
            .map(|t| t.revision)
    }
    fn is_session_live(&self, id: &str) -> bool {
        self.threads
            .iter()
            .any(|thread| thread.transcript.session == id && thread.state.running())
    }
    session_view::delegate_view_state!(view);
}

impl ComposerHost for Host {
    fn composer_edit(&self) -> &TextEdit {
        &self.threads[self.active].draft
    }
    fn composer_edit_mut(&mut self) -> &mut TextEdit {
        &mut self.threads[self.active].draft
    }
    fn composer_toolbar_items(&self, _: &Pal, _: &str, _: bool) -> Vec<El> {
        vec![rune::spacer().key("room").h(28.0).min_w(0.0)]
    }
    fn composer_placeholder(&self) -> String {
        format!("Message {}…", self.threads[self.active].harness.label())
    }
    fn composer_send(&mut self, tx: &mut Tx) {
        let thread = &mut self.threads[self.active];
        let prompt = thread.draft.text.trim().to_owned();
        if prompt.is_empty()
            || !matches!(thread.state, TurnState::Idle)
            || self.storage_error.is_some()
        {
            return;
        }
        let id = opencode_kit::client::message_id();
        let Some(db) = self.history.as_mut() else {
            return;
        };
        let outbound = if thread.handoff {
            match super::history::handoff_prompt(&thread.transcript, &prompt) {
                Ok(prompt) => prompt,
                Err(error) => {
                    thread.notice = Some(error);
                    return;
                }
            }
        } else {
            prompt.clone()
        };
        thread.notice = None;
        if let Err(error) = db.start(thread, &id, &prompt) {
            self.storage_error = Some(error.to_string());
            return;
        }
        thread.state = TurnState::Running {
            id: id.clone(),
            approval: None,
        };
        thread.transcript.messages.push(Message::User {
            id: id.clone(),
            text: prompt.clone(),
        });
        thread
            .transcript
            .messages
            .push(Message::Assistant(Assistant {
                id: format!("{id}-reply"),
                created: now_ms(),
                agent: Some(thread.harness.label().into()),
                ..Assistant::default()
            }));
        let start = || -> Result<(), String> {
            if thread.session.is_none() {
                let path = self.workspace.as_ref().map_err(Clone::clone)?;
                let wake = self.wake.clone().ok_or("Window has not started")?;
                thread.session = Some(Session::start(
                    thread.harness,
                    path.clone(),
                    thread.native.clone(),
                    db.root.clone(),
                    wake,
                )?);
            }
            thread
                .session
                .as_ref()
                .unwrap()
                .command(Command::Prompt(outbound))
        };
        match start() {
            Ok(()) => {
                thread.draft = TextEdit::new("");
                thread.draft.focused = true;
            }
            Err(error) => {
                thread.event(Event::Error(error));
                if let Some(Message::Assistant(reply)) = thread.transcript.messages.last()
                    && let Err(error) = db.finish(&id, reply)
                {
                    self.storage_error = Some(error.to_string());
                }
            }
        }
        thread.revision += 1;
        let session = thread.transcript.session.clone();
        composer::land(self, &session, &id, "prompt", tx);
    }
    fn composer_on_key(&mut self, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        if self.threads[self.active].state.running() && composer::is_stop_shortcut(ev) {
            self.composer_stop(tx);
            return true;
        }
        false
    }
    fn composer_stop(&mut self, _: &mut Tx) {
        let thread = &mut self.threads[self.active];
        if let Some(session) = &thread.session {
            let _ = session.command(Command::Cancel);
        }
    }
}

pub fn setup(host: &mut Host, wake: Waker) {
    host.view.setup(wake.clone(), false);
    host.wake = Some(wake);
}

pub fn poll(host: &mut Host, now: f64, tx: &mut Tx) -> bool {
    host.clock = now;
    let mut changed = host.review.poll();
    for thread in &mut host.threads {
        for _ in 0..128 {
            let Some(session) = &thread.session else {
                break;
            };
            match session.events.try_recv() {
                Ok(event) => {
                    let terminal = matches!(
                        event,
                        Event::Error(_) | Event::Disconnected(_) | Event::Done
                    );
                    if let Event::Bound(id) = &event
                        && let Some(db) = &host.history
                        && let Err(error) = db.bind(&thread.transcript.session, id)
                    {
                        host.storage_error = Some(error.to_string());
                    }
                    let completed_id =
                        if terminal && let TurnState::Running { id, .. } = &thread.state {
                            Some(id.clone())
                        } else {
                            None
                        };
                    thread.event(event);
                    if terminal
                        && !matches!(thread.state, TurnState::Interrupted)
                        && let Some(id) = completed_id
                        && let Some(db) = &mut host.history
                        && let Some(Message::Assistant(reply)) = thread.transcript.messages.last()
                        && let Err(error) = db.finish(&id, reply)
                    {
                        host.storage_error = Some(error.to_string());
                    }
                    changed = true;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    thread.session = None;
                    if thread.state.running() {
                        thread.event(Event::Disconnected("Harness connection closed".into()));
                    }
                    changed = true;
                    break;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
            }
        }
        if thread
            .session
            .as_ref()
            .is_some_and(|s| !s.events.is_empty())
        {
            if let Some(wake) = &host.wake {
                wake();
            }
        }
    }
    changed | session_view::poll(host, now, tx)
}

mod view;
pub use view::view;
