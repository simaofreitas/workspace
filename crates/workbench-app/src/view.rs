//! The main window: threads, the selected thread, and its live event feed.

use crate::bridge::{self, ToNet, ToUi};
use crate::look::{self, Look};
use futures::StreamExt;
use gpui_kit::component::button::*;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::collections::HashSet;
use tokio::sync::mpsc::UnboundedSender;
use workbench::config::Config;
use workbench::schema::{
    ActorKind, Artifact, Event, EventType, Session, StageStatus, Thread, ThreadStatus,
};

/// A question waiting for the person, from an agent or a gate between stages.
struct Question {
    gate: String,
    title: String,
    role: Option<String>,
    stage_gate: bool,
}

pub struct Workbench {
    net: UnboundedSender<ToNet>,
    daemon: Result<String, String>,
    threads: Vec<Thread>,
    selected: Option<String>,
    thread: Option<Thread>,
    sessions: Vec<Session>,
    artifacts: Vec<Artifact>,
    events: Vec<Event>,
    notice: Option<String>,
    message: Entity<InputState>,
    /// Whether the daemon is signed in to the product pipeline; None until it says.
    pipeline: Option<workbench::pipeline::Status>,
}

impl Workbench {
    pub fn new(
        config: Config,
        open: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (net, mut from_net) = bridge::start(config);
        cx.spawn(async move |this, cx| {
            while let Some(message) = from_net.next().await {
                if this
                    .update(cx, |this, cx| this.receive(message, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let message = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Message the agent… (Enter to send)")
        });
        cx.subscribe_in(
            &message,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.send_message(window, cx);
                }
            },
        )
        .detach();
        if let Some(thread) = &open {
            let _ = net.send(ToNet::Select(thread.clone()));
        }
        Self {
            net,
            daemon: Ok(String::new()),
            threads: vec![],
            selected: open,
            thread: None,
            sessions: vec![],
            artifacts: vec![],
            events: vec![],
            notice: None,
            message,
            pipeline: None,
        }
    }

    fn receive(&mut self, message: ToUi, cx: &mut Context<Self>) {
        match message {
            ToUi::Status(status) => self.daemon = status,
            ToUi::Threads(threads) => {
                if self.selected.is_none()
                    && let Some(first) = threads.iter().find(|t| waiting(t)).or(threads.first())
                {
                    self.select(first.id.clone(), cx);
                }
                self.threads = threads;
            }
            ToUi::Detail(detail) => {
                let bridge::Detail {
                    thread,
                    sessions,
                    artifacts,
                } = *detail;
                if Some(&thread.id) == self.selected.as_ref() {
                    self.thread = Some(thread);
                    self.sessions = sessions;
                    self.artifacts = artifacts;
                }
            }
            ToUi::Event(event) => {
                if Some(&event.thread) == self.selected.as_ref()
                    && self.events.last().is_none_or(|e| e.seq < event.seq)
                {
                    self.events.push(event);
                }
            }
            ToUi::Notice(text) => self.notice = Some(text),
            ToUi::Pipeline(status) => self.pipeline = Some(status),
        }
        cx.notify();
    }

    fn select(&mut self, thread: String, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&thread) {
            return;
        }
        self.selected = Some(thread.clone());
        self.thread = None;
        self.sessions.clear();
        self.artifacts.clear();
        self.events.clear();
        self.notice = None;
        let _ = self.net.send(ToNet::Select(thread));
        cx.notify();
    }

    fn send_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.message.read(cx).value().trim().to_string();
        let Some(thread) = self.selected.clone() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let _ = self.net.send(ToNet::Say {
            thread,
            role: None,
            text,
        });
        self.message
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn role_of(&self, session: &Option<String>) -> String {
        session
            .as_ref()
            .and_then(|id| self.sessions.iter().find(|s| &s.id == id))
            .map(|s| s.role.clone())
            .unwrap_or_else(|| "agent".into())
    }

    /// Questions opened and not yet answered, from the events.
    fn questions(&self) -> Vec<Question> {
        let mut open: Vec<Question> = vec![];
        for event in &self.events {
            match event.kind {
                EventType::GateOpened => {
                    if let Some(gate) = event.data["gate"].as_str() {
                        open.push(Question {
                            gate: gate.into(),
                            title: event.summary.clone(),
                            role: event.session.as_ref().map(|_| self.role_of(&event.session)),
                            stage_gate: event.data["stage"].is_string(),
                        });
                    }
                }
                EventType::GateDecided => {
                    if let Some(gate) = event.data["gate"].as_str() {
                        open.retain(|q| q.gate != gate);
                    }
                }
                EventType::SessionEnded => {
                    let ended = event
                        .session
                        .as_ref()
                        .map(|s| self.role_of(&Some(s.clone())));
                    open.retain(|q| q.stage_gate || q.role != ended);
                }
                EventType::ThreadStatus
                    if matches!(
                        event.data["status"].as_str(),
                        Some("done" | "failed" | "stopped")
                    ) =>
                {
                    open.clear();
                }
                _ => {}
            }
        }
        open
    }
}

/// A sidebar section: its label and which threads it holds.
type Group = (&'static str, fn(&Thread) -> bool);

fn waiting(thread: &Thread) -> bool {
    thread.status == ThreadStatus::Waiting
}

fn status_word(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

// Status colors come from the skin, so every theme file can set them.
pub(crate) fn amber(theme: &Theme) -> Hsla {
    theme.warning
}

fn green(theme: &Theme) -> Hsla {
    theme.success
}

fn blue(theme: &Theme) -> Hsla {
    theme.info
}

fn violet(theme: &Theme) -> Hsla {
    theme.magenta
}

fn red(theme: &Theme) -> Hsla {
    theme.danger
}

/// The border and fill of something waiting on the person, tinted from the warning color.
fn waiting_border(theme: &Theme) -> Hsla {
    theme.warning.opacity(0.45)
}

fn dot(color: Hsla) -> Div {
    div().size(px(7.)).rounded_full().bg(color).flex_none()
}

pub(crate) fn chip(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .px_1p5()
        .py_0p5()
        .rounded(theme.radius * 0.75)
        .bg(theme.secondary)
        .text_xs()
        .font_family(theme.mono_font_family.clone())
        .text_color(theme.muted_foreground)
        .child(text.into())
}

pub(crate) fn section_label(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .px_2()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(text.into())
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let layout = cx.global::<Look>().layout.clone();
        let look = cx.global::<Look>().clone();
        let brief = self
            .artifacts
            .iter()
            .rev()
            .find(|a| a.kind == "brief")
            .and_then(|a| serde_json::from_str::<serde_json::Value>(&a.body).ok())
            .filter(|_| layout.brief);
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .child(self.render_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_sidebar(cx))
                    .child(self.render_thread(window, cx))
                    .children(
                        brief.map(|b| crate::brief::panel(&b, layout.brief_width, &theme, &look)),
                    )
                    .when(layout.events, |el| el.child(self.render_events(cx))),
            )
    }
}

impl Workbench {
    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let look = cx.global::<Look>().clone();
        let (color, text) = match &self.daemon {
            Ok(url) if url.is_empty() => (amber(&theme), "connecting…".to_string()),
            Ok(url) => (
                green(&theme),
                format!("daemon · {}", url.trim_start_matches("http://")),
            ),
            Err(error) => (red(&theme), error.clone()),
        };
        h_flex()
            .h(look.space(38.).max(px(30.)))
            .flex_none()
            .px(look.space(12.))
            .gap(look.space(12.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Workbench"))
            .children(
                self.thread
                    .as_ref()
                    .and_then(|t| t.repo.clone())
                    .map(|repo| {
                        div()
                            .text_color(theme.muted_foreground)
                            .child(repo.rsplit('/').next().unwrap_or("").to_string())
                    }),
            )
            .child(div().flex_1())
            .children(self.selected.as_ref().map(|id| {
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(format!("solea://thread/{id}"))
            }))
            .children(look.error.clone().map(|error| {
                div()
                    .max_w(px(420.))
                    .truncate()
                    .text_xs()
                    .text_color(red(&theme))
                    .child(format!("config: {error}"))
            }))
            .children(self.pipeline.clone().map(|status| {
                if status.signed_in {
                    h_flex()
                        .id("pipeline")
                        .gap_1p5()
                        .px_2()
                        .py_0p5()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(dot(green(&theme)))
                        .child("pipeline")
                } else {
                    h_flex()
                        .id("pipeline")
                        .gap_1p5()
                        .px_2()
                        .py_0p5()
                        .rounded(theme.radius)
                        .text_xs()
                        .text_color(theme.foreground)
                        .cursor_pointer()
                        .hover(|el| el.bg(theme.secondary))
                        .on_click(cx.listener(|this, _, _, _| {
                            let _ = this.net.send(ToNet::PipelineSignIn);
                        }))
                        .child(dot(amber(&theme)))
                        .child("Sign in to the pipeline")
                }
            }))
            .child(
                div()
                    .id("skin")
                    .px_2()
                    .py_0p5()
                    .rounded(theme.radius)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .hover(|el| el.bg(theme.secondary))
                    .on_click(cx.listener(|_, _, _, cx| look::next_skin(cx)))
                    .child(format!(
                        "{} · {}",
                        look.skin,
                        if look.dark { "dark" } else { "light" }
                    )),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .px_2()
                    .py_0p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(dot(color))
                    .child(text),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let look = cx.global::<Look>().clone();
        let groups: [Group; 3] = [
            ("WAITING ON YOU", |t| t.status == ThreadStatus::Waiting),
            ("RUNNING", |t| {
                matches!(t.status, ThreadStatus::Running | ThreadStatus::Queued)
            }),
            ("DONE", |t| {
                matches!(
                    t.status,
                    ThreadStatus::Done | ThreadStatus::Failed | ThreadStatus::Stopped
                )
            }),
        ];
        let mut column = v_flex()
            .id("sidebar")
            .w(px(look.layout.sidebar_width))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p(look.space(8.))
            .gap(look.space(16.))
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(
                div()
                    .px_2()
                    .py_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .text_color(theme.muted_foreground)
                    .child("+ New thread   ⌘N"),
            );
        for (label, keep) in groups {
            let threads: Vec<&Thread> = self.threads.iter().filter(|t| keep(t)).collect();
            if threads.is_empty() {
                continue;
            }
            let mut group = v_flex().gap_0p5().child(section_label(
                format!("{label} · {}", threads.len()),
                &theme,
            ));
            for thread in threads {
                let id = thread.id.clone();
                let selected = self.selected.as_ref() == Some(&thread.id);
                let (sub_color, sub) = match thread.status {
                    ThreadStatus::Waiting => (amber(&theme), format!("waiting · {}", thread.kind)),
                    ThreadStatus::Failed => (red(&theme), format!("failed · {}", thread.kind)),
                    ThreadStatus::Running | ThreadStatus::Queued => {
                        let stage = thread
                            .stages
                            .iter()
                            .find(|s| s.status == StageStatus::Running);
                        (
                            theme.muted_foreground,
                            format!(
                                "{} · {}",
                                thread.kind,
                                stage.map_or("starting", |s| s.name.as_str())
                            ),
                        )
                    }
                    _ => (
                        theme.muted_foreground,
                        format!("{} · {}", thread.kind, status_word(&thread.status)),
                    ),
                };
                group = group.child(
                    v_flex()
                        .id(SharedString::from(id.clone()))
                        .px(look.space(8.))
                        .py(look.space(6.))
                        .rounded(theme.radius)
                        .when(selected, |el| el.bg(theme.sidebar_accent))
                        .hover(|el| el.bg(theme.sidebar_accent))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.select(id.clone(), cx)))
                        .child(div().truncate().child(thread.title.clone()))
                        .child(div().text_xs().text_color(sub_color).child(sub)),
                );
            }
            column = column.child(group);
        }
        column
    }

    fn render_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let look = cx.global::<Look>().clone();
        let Some(thread) = self.thread.clone() else {
            let text = match &self.daemon {
                Err(error) => format!("The workbench daemon isn't running: {error}"),
                Ok(_) if self.threads.is_empty() => {
                    "No threads yet. Start one with: wb start \"…\"".to_string()
                }
                Ok(_) => "Loading…".to_string(),
            };
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child(text);
        };
        let questions = self.questions();
        let id = thread.id.clone();
        let (stop_id, ship_id) = (id.clone(), id.clone());

        let header = h_flex()
            .gap_3()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(thread.title.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(chip(thread.kind.clone(), &theme))
                            .children(thread.branch.clone().map(|b| chip(b, &theme)))
                            .children(
                                thread
                                    .base_ref
                                    .clone()
                                    .map(|b| chip(format!("from {b}"), &theme)),
                            )
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                format!(
                                    "{} sessions · {} artifacts · {}",
                                    self.sessions.len(),
                                    self.artifacts.len(),
                                    status_word(&thread.status)
                                ),
                            )),
                    ),
            )
            .child(
                Button::new("ship")
                    .label("Ship")
                    .outline()
                    .on_click(cx.listener(move |this, _, _, _| {
                        let _ = this.net.send(ToNet::Ship(ship_id.clone()));
                    })),
            )
            .child(
                Button::new("stop")
                    .label("Stop")
                    .outline()
                    .on_click(cx.listener(move |this, _, _, _| {
                        let _ = this.net.send(ToNet::Stop(stop_id.clone()));
                    })),
            );

        let stages = h_flex()
            .gap_2()
            .flex_wrap()
            .children(thread.stages.iter().enumerate().map(|(i, stage)| {
                let (color, word, border) = match stage.status {
                    StageStatus::Done => (green(&theme), "done", theme.border),
                    StageStatus::Running => (blue(&theme), "running", theme.border),
                    StageStatus::Waiting => (amber(&theme), "waiting", waiting_border(&theme)),
                    StageStatus::Failed => (red(&theme), "failed", theme.border),
                    StageStatus::Skipped => (theme.muted_foreground, "skipped", theme.border),
                    StageStatus::Pending => (theme.muted_foreground, "pending", theme.border),
                };
                let gate_waiting =
                    stage.status == StageStatus::Running && questions.iter().any(|q| q.stage_gate);
                let (color, word, border) = if gate_waiting {
                    (amber(&theme), "your approval", waiting_border(&theme))
                } else {
                    (color, word, border)
                };
                h_flex()
                    .flex_1()
                    .min_w(px(140.))
                    .gap_2()
                    .px(look.space(12.))
                    .py(look.space(8.))
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(border)
                    .bg(theme.secondary)
                    .child(dot(color))
                    .child(div().font_weight(FontWeight::MEDIUM).child(format!(
                        "{} · {}",
                        i + 1,
                        stage.name
                    )))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(color).child(word))
            }));

        let sessions =
            h_flex()
                .gap_2()
                .flex_wrap()
                .items_start()
                .children(self.sessions.iter().map(|s| {
                    let state = status_word(&s.status);
                    let color = match state.as_str() {
                        "done" => green(&theme),
                        "failed" => red(&theme),
                        "waiting" | "idle" => amber(&theme),
                        "stopped" => theme.muted_foreground,
                        _ => blue(&theme),
                    };
                    let place = s
                        .worktree
                        .as_ref()
                        .and_then(|w| w.path.rsplit('/').next().map(str::to_string))
                        .unwrap_or_else(|| "scratch folder".into());
                    v_flex()
                        .flex_1()
                        .flex_basis(px(0.))
                        .min_w(px(200.))
                        .gap_1()
                        .p(look.space(12.))
                        .rounded(theme.radius_lg)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(dot(color))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(s.role.clone()),
                                )
                                .child(div().flex_1())
                                .child(div().flex_none().text_xs().text_color(color).child(state)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{} · {} stage", s.agent.kind.label(), s.stage)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(place),
                        )
                        .when(!s.blind_to.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(violet(&theme))
                                    .child("blind to the other reviewers"),
                            )
                        })
                }));

        let asks = (!questions.is_empty()).then(|| {
            v_flex()
                .gap_2()
                .p(look.space(12.))
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(waiting_border(&theme))
                .bg(theme.warning.opacity(0.07))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(amber(&theme))
                        .child("Waiting on you"),
                )
                .children(questions.into_iter().map(|q| {
                    let who = q
                        .role
                        .clone()
                        .map(|r| format!("{r} asks"))
                        .unwrap_or_else(|| "gate".into());
                    let mut row = h_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .w(px(110.))
                                .child(who),
                        )
                        .child(div().flex_1().child(q.title.clone()));
                    let choices: Vec<(&str, &str)> = if q.stage_gate {
                        vec![("Approve", "approve"), ("Reject", "reject")]
                    } else {
                        vec![("Allow", "allow"), ("Always", "always"), ("Deny", "deny")]
                    };
                    for (i, (label, choice)) in choices.into_iter().enumerate() {
                        let gate = q.gate.clone();
                        let button =
                            Button::new(SharedString::from(format!("{}-{choice}", q.gate)))
                                .label(label)
                                .small();
                        let button = if i == 0 {
                            button.warning()
                        } else {
                            button.outline()
                        };
                        row = row.child(button.on_click(cx.listener(move |this, _, _, _| {
                            let _ = this.net.send(ToNet::Decide {
                                gate: gate.clone(),
                                choice: choice.to_string(),
                            });
                        })));
                    }
                    row
                }))
        });

        let mut conversation = v_flex()
            .id("conversation")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .pr_2();
        let mut speaker: Option<String> = None;
        let ended: HashSet<&str> = self
            .events
            .iter()
            .filter(|e| e.kind == EventType::SessionTool && e.data["status"] != "running")
            .filter_map(|e| e.data["tool_call"].as_str())
            .collect();
        for event in &self.events {
            let text = match event.kind {
                EventType::SessionMessage => event.data["text"]
                    .as_str()
                    .map(|t| (t.trim().to_string(), theme.foreground)),
                EventType::UserMessage => event.data["text"]
                    .as_str()
                    .map(|t| (format!("> {}", t.trim()), theme.cyan)),
                EventType::SessionTool => {
                    tool_line(event, &ended).map(|t| (t, theme.muted_foreground))
                }
                EventType::ArtifactCreated if event.actor.kind == ActorKind::Integration => {
                    Some((format!("◆ {}", event.summary), violet(&theme)))
                }
                EventType::ArtifactCreated => {
                    Some((format!("◆ published {}", event.summary), violet(&theme)))
                }
                _ => None,
            };
            let Some((text, color)) = text else { continue };
            if text.is_empty() {
                continue;
            }
            let who = if event.kind == EventType::UserMessage {
                "you".to_string()
            } else if event.actor.kind == ActorKind::Integration {
                event.actor.id.clone()
            } else {
                self.role_of(&event.session)
            };
            if speaker.as_ref() != Some(&who) {
                conversation = conversation.child(
                    div()
                        .pt_2()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(who.clone()),
                );
                speaker = Some(who);
            }
            conversation = conversation.child(div().text_color(color).child(text));
        }

        let composer = h_flex()
            .gap_2()
            .child(div().flex_1().child(Input::new(&self.message)))
            .child(
                Button::new("send")
                    .label("Send")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.send_message(window, cx))),
            );
        let _ = window;

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p(look.space(16.))
            .gap(look.space(12.))
            .child(header)
            .when(!thread.stages.is_empty(), |el| el.child(stages))
            .child(sessions)
            .children(asks)
            .children(
                self.notice
                    .clone()
                    .map(|n| div().text_xs().text_color(theme.muted_foreground).child(n)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p(look.space(12.))
                    .gap(look.space(8.))
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child("CONVERSATION"),
                    )
                    .child(conversation)
                    .child(composer),
            )
    }

    fn render_events(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let look = cx.global::<Look>().clone();
        let last = self.events.last().map_or(0, |e| e.seq);
        let rows = self
            .events
            .iter()
            .rev()
            .filter(|e| {
                !matches!(
                    e.kind,
                    EventType::SessionMessage | EventType::SessionThought
                )
            })
            .take(200)
            .map(|e| {
                let name = serde_json::to_value(e.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                let color = match e.kind {
                    EventType::GateOpened => amber(&theme),
                    EventType::IntegrationEvent | EventType::ThreadShipped => blue(&theme),
                    EventType::ArtifactCreated => violet(&theme),
                    _ => theme.foreground,
                };
                let detail = if e.summary.is_empty() {
                    e.data["status"].as_str().unwrap_or("").to_string()
                } else {
                    e.summary.clone()
                };
                h_flex()
                    .gap_2()
                    .px(look.space(12.))
                    .py(look.space(4.))
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .child(
                        div()
                            .w(px(26.))
                            .text_color(theme.muted_foreground)
                            .child(e.seq.to_string()),
                    )
                    .child(div().w(px(120.)).flex_none().text_color(color).child(name))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(detail),
                    )
            });
        v_flex()
            .w(px(look.layout.events_width))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_l_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .px(look.space(12.))
                    .py(look.space(8.))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Events"))
                    .child(
                        div()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .child(format!("seq {last} · live")),
                    )
                    .child(div().flex_1())
                    .child(dot(green(&theme))),
            )
            .child(
                v_flex()
                    .id("events")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .py_1()
                    .children(rows),
            )
    }
}

/// One line per tool call: shown while it runs, then replaced by its result.
fn tool_line(event: &Event, ended: &HashSet<&str>) -> Option<String> {
    let status = event.data["status"].as_str().unwrap_or("");
    let id = event.data["tool_call"].as_str().unwrap_or("");
    if event.summary.is_empty() || status == "running" && ended.contains(id) {
        return None;
    }
    let mark = match status {
        "done" => "✓",
        "failed" => "✗",
        _ => "…",
    };
    Some(match event.data["detail"].as_str() {
        Some(detail) => format!("⏺ {}  {detail}  {mark}", event.summary),
        None => format!("⏺ {}  {mark}", event.summary),
    })
}
