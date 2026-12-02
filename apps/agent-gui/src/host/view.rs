use super::{Host, Thread, TurnState};
use crate::protocol::{Command, Harness};
use rune::{Cx, El, col, row, text};
use session_view::{composer, palette::pal};

pub fn view(host: &Host, cx: &mut Cx<Host>) -> El {
    let p = pal(cx.system_dark());
    let thread = &host.threads[host.active];
    let mut tabs = row().key("harnesses").gap(4.0).padding(8.0);
    for &harness in Harness::ALL {
        let index = if thread.harness == harness {
            host.active
        } else {
            host.threads
                .iter()
                .rposition(|t| t.harness == harness)
                .unwrap()
        };
        let item = &host.threads[index];
        tabs = tabs.child(
            composer::ghost(
                p,
                item.harness.label(),
                item.harness.label(),
                false,
                if index == host.active {
                    p.text
                } else {
                    p.muted
                },
            )
            .on_press_tx(move |s: &mut Host, tx| {
                s.active = index;
                tx.instant();
            }),
        );
    }
    let mut navigation = row().key("thread-navigation").padding(8.0).gap(8.0);
    let peers: Vec<_> = host
        .threads
        .iter()
        .enumerate()
        .filter(|(_, t)| t.harness == thread.harness)
        .map(|(i, _)| i)
        .collect();
    let position = peers.iter().position(|i| *i == host.active).unwrap();
    navigation = navigation.child(
        composer::ghost(p, "open-project", "Open project", false, p.text).on_press_tx(
            |_s: &mut Host, tx| {
                tx.open_folder(
                    rune::FileDialogOptions::default(),
                    |s: &mut Host, result, tx| {
                        let open = || -> Result<(), String> {
                            let Some(folder) = result.map_err(|e| e.to_string())? else {
                                return Ok(());
                            };
                            if s.workspace.as_ref().ok() == Some(&folder) {
                                return Ok(());
                            }
                            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                            std::process::Command::new(exe)
                                .arg("--project")
                                .arg(folder)
                                .spawn()
                                .map_err(|e| e.to_string())?;
                            Ok(())
                        };
                        if let Err(e) = open() {
                            s.threads[s.active].notice = Some(e);
                        }
                        tx.instant();
                    },
                );
            },
        ),
    );
    navigation = navigation
        .child(
            text(
                host.workspace
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            )
            .color(p.muted),
        )
        .child(text(format!("Thread {} of {}", position + 1, peers.len())).color(p.text));
    for (key, index) in [
        ("Previous", position.checked_sub(1)),
        ("Next", Some(position + 1)),
    ] {
        if let Some(&index) = index.and_then(|i| peers.get(i)) {
            navigation = navigation.child(composer::ghost(p, key, key, false, p.text).on_press_tx(
                move |s: &mut Host, tx| {
                    s.active = index;
                    tx.instant();
                },
            ));
        }
    }
    navigation = navigation.child(
        composer::ghost(p, "new-thread", "New thread", false, p.text).on_press_tx(
            |s: &mut Host, tx| {
                let harness = s.threads[s.active].harness;
                s.threads
                    .push(Thread::new(harness, opencode_kit::client::message_id()));
                s.active = s.threads.len() - 1;
                tx.instant();
            },
        ),
    );
    if !thread.state.running()
        && !matches!(thread.state, TurnState::Interrupted)
        && !thread.transcript.messages.is_empty()
    {
        navigation = navigation.child(
            composer::ghost(p, "handoff", "Hand off", false, p.text).on_press_tx(
                |s: &mut Host, tx| {
                    let thread = &mut s.threads[s.active];
                    thread.choosing_harness = !thread.choosing_harness;
                    tx.instant();
                },
            ),
        );
    }
    navigation = navigation.child(
        composer::ghost(
            p,
            "toggle-review",
            if host.review.open {
                "Conversation"
            } else {
                "Tracked changes"
            },
            false,
            p.text,
        )
        .on_press_tx(|s: &mut Host, tx| {
            s.review.open = !s.review.open;
            if s.review.open
                && let (Ok(path), Some(wake)) = (&s.workspace, &s.wake)
            {
                s.review.refresh(path.clone(), wake.clone());
            }
            tx.instant();
        }),
    );
    if host.review.open {
        return col()
            .w_full()
            .h_full()
            .fill(p.bg_base)
            .child(tabs)
            .child(navigation)
            .children(
                (!host.review.status.is_empty())
                    .then(|| text(host.review.status.clone()).color(p.muted)),
            )
            .child(
                opencode_code_view::DiffViewer::new(
                    "tracked-changes",
                    |s: &Host| &s.review.document,
                    |s: &mut Host| &mut s.review.document,
                )
                .build(host, p),
            );
    }
    let mut panel = col()
        .w_full()
        .h_full()
        .fill(p.bg_base)
        .child(tabs)
        .child(navigation)
        .child(session_view::timeline_area(
            host,
            p,
            &thread.transcript.session,
            Some(&thread.transcript),
            Vec::new(),
            None,
        ));
    if thread.choosing_harness && !thread.state.running() {
        let mut choices = row()
            .gap(4.0)
            .child(text("Continue this thread with").color(p.muted));
        for &target in Harness::ALL.iter().filter(|h| **h != thread.harness) {
            choices = choices.child(
                composer::ghost(
                    p,
                    &format!("handoff-{}", target.label()),
                    target.label(),
                    false,
                    p.text,
                )
                .on_press_tx(move |s: &mut Host, tx| {
                    let thread = &mut s.threads[s.active];
                    if thread.state.running() {
                        return;
                    }
                    let Some(db) = &mut s.history else { return };
                    if let Err(error) = db.handoff(&thread.transcript.session, target) {
                        s.storage_error = Some(error.to_string());
                        return;
                    }
                    let old = thread.harness;
                    thread.harness = target;
                    thread.handoff = true;
                    thread.native = None;
                    thread.session = None;
                    thread.choosing_harness = false;
                    if !s.threads.iter().any(|t| t.harness == old) {
                        s.threads
                            .push(Thread::new(old, opencode_kit::client::message_id()));
                    }
                    tx.instant();
                }),
            );
        }
        panel = panel.child(choices);
    }
    if thread.handoff {
        panel = panel.child(
            text(format!(
                "Your next message shares this conversation with {}.",
                thread.harness.label()
            ))
            .color(p.muted),
        );
    }
    if let Some(message) = &thread.notice {
        panel = panel.child(text(message.clone()).color(p.danger));
    }
    if let Some((id, title, options)) = thread.state.approval() {
        let mut actions = row().gap(4.0);
        for (option, label) in options {
            let (request, answer) = (id.clone(), option.clone());
            actions = actions.child(
                composer::ghost(p, option, label, false, p.text).on_press_tx(
                    move |s: &mut Host, tx| {
                        let t = &mut s.threads[s.active];
                        if t.state.approval().is_some_and(|(id, _, _)| id == &request)
                            && let Some(session) = &t.session
                            && session
                                .command(Command::Answer(request.clone(), answer.clone()))
                                .is_ok()
                        {
                            if let TurnState::Running { approval, .. } = &mut t.state {
                                *approval = None;
                            }
                        }
                        tx.instant();
                    },
                ),
            );
        }
        panel = panel.child(
            col()
                .padding(8.0)
                .child(
                    col()
                        .max_h(160.0)
                        .scroll(rune::ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(text(title.clone()).wrap_anywhere().color(p.text)),
                )
                .child(actions),
        );
    }
    if let Some(error) = &host.storage_error {
        return panel.child(text(error.clone()).color(p.text));
    }
    if matches!(thread.state, TurnState::Interrupted) {
        return panel.child(
            text("Interrupted turn. Check the workspace and start a new thread.").color(p.text),
        );
    }
    panel
        .child(composer::dock(host, p))
        .children(session_view::overlays(host, p, cx))
}
