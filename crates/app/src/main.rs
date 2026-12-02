#![allow(dead_code, clippy::possible_missing_else)]
mod persist;
mod provider;
mod subagents;
mod theme;

use eframe::egui::{self, ScrollArea, SidePanel, TextEdit, Ui};
use openchat_opencode::{ManagedConfig, ManagedServer, OpenCodeClient};
use openchat_slop::{prompt::slop_law_prompt, SlopLint, SlopLintConfig};
use provider::{
    Message as ProviderMessage, MockProvider, OpenAICompatProvider, OpenCodeProvider,
    Provider, QwenProvider,
};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_title("openchat"),
        ..Default::default()
    };
    eframe::run_native(
        "openchat",
        options,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(OpenChatApp::load_or_default()))
        }),
    )
}
struct Conversation {
    id: u64,
    title: String,
    preview: String,
    provider: ProviderChoice,
    model_override: String,
    base_url_override: String,
    slop_law_enabled: bool,
    ask_user_enabled: bool,
}
#[derive(Clone, PartialEq, Debug)]
struct Message {
    role: Role,
    body: String,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Role {
    User,
    Assistant,
    System,
}
struct Skill {
    name: String,
    description: String,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct AppSettings {
    slop_law_default: bool,
    show_conversation_list: bool,
    show_skills_panel: bool,
    font_size: f32,
    default_provider: String,
    openai_base_url: String,
    openai_model: String,
    confirm_clear_conversations: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            slop_law_default: true,
            show_conversation_list: true,
            show_skills_panel: true,
            font_size: 14.0,
            default_provider: "mock".into(),
            openai_base_url: String::new(),
            openai_model: String::new(),
            confirm_clear_conversations: true,
        }
    }
}

#[derive(Default)]
struct OpenChatApp {
    conversations: Vec<Conversation>,
    messages: Vec<Message>,
    skills: Vec<Skill>,
    selected: Option<u64>,
    draft: String,
    reply_rx: Option<Receiver<StreamEvent>>,
    pending: bool,
    subagents: Vec<subagents::SubagentStatus>,
    selected_messages: Vec<usize>,
    selection_anchor: Option<usize>,
    attachment_entry: String,
    saved_image: Option<String>,
    lint_output: Option<String>,
    show_settings: bool,
    settings: AppSettings,
    settings_selected: usize,
    opencode_limits: String,
    opencode_status: String,
    managed_server: Option<ManagedServer>,
}
#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum ProviderChoice {
    #[default]
    Mock,
    OpenAICompat,
    Qwen,
    OpenCode,
}
enum StreamEvent {
    Chunk(String),
    Finished(Result<(), String>),
}
#[derive(Clone, Copy)]
enum SelectionAction {
    Select(usize),
    ToHere(usize),
    Toggle(usize, bool),
}
impl OpenChatApp {
    fn load_or_default() -> Self {
        let mut app = Self::default();
        app.settings = Self::load_settings();
        if let Some((conversations, messages, selected)) = persist::load(persist::DEFAULT_PATH) {
            app.conversations = conversations;
            app.messages = messages;
            app.selected = selected.filter(|id| app.conversations.iter().any(|c| c.id == *id));
        }
        app
    }
    fn load_settings() -> AppSettings {
        std::fs::read_to_string("openchat-settings.json")
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }
    fn save_settings(&self) {
        if let Ok(text) = serde_json::to_string_pretty(&self.settings) {
            let _ = std::fs::write("openchat-settings.json", text);
        }
    }
    fn save_state(&self) {
        persist::save(
            persist::DEFAULT_PATH,
            &self.conversations,
            &self.messages,
            self.selected,
        );
    }
    fn select_conversation(&mut self, id: u64) {
        self.selected = Some(id);
        self.messages.clear();
        self.selected_messages.clear();
        self.selection_anchor = None;
        self.lint_output = None;
        self.save_state();
    }
    fn insert_attachment(&mut self, kind: &str) {
        let path = self.attachment_entry.trim();
        if path.is_empty() {
            return;
        }
        if !self.draft.is_empty() && !self.draft.ends_with(' ') {
            self.draft.push(' ');
        }
        self.draft.push_str(&format!("[[{kind}:{path}]]"));
        self.attachment_entry.clear();
    }
    fn run_slop_lint(&mut self) {
        let lint = SlopLint::new(SlopLintConfig::default());
        let mut report = String::new();
        for (index, message) in self.messages.iter().enumerate() {
            let findings = lint.check(&message.body);
            if !findings.is_empty() {
                report.push_str(&format!(
                    "#{} ({:?}): {:?}\n",
                    index + 1,
                    message.role,
                    findings
                ));
            }
        }
        self.lint_output = Some(if report.is_empty() {
            "No slop found.".into()
        } else {
            report
        });
    }
    fn managed_server_url(&self) -> Option<String> {
        self.managed_server
            .as_ref()
            .map(|server| server.base_url().to_string())
    }
    fn start_managed_server(&mut self) {
        if self.managed_server.is_some() {
            self.opencode_status = "Managed OpenCode is already running.".into();
            return;
        }
        self.opencode_status = "Starting managed OpenCode…".into();
        match ManagedServer::start(ManagedConfig::default()) {
            Ok(server) => {
                self.managed_server = Some(server);
                self.opencode_status = format!("Running at {}", self.managed_server_url().unwrap_or_default());
            }
            Err(error) => {
                self.opencode_status = format!("Failed to start OpenCode: {error}");
            }
        }
    }
    fn stop_managed_server(&mut self) {
        if let Some(server) = self.managed_server.take() {
            match server.stop() {
                Ok(()) => self.opencode_status = "Managed OpenCode stopped.".into(),
                Err(error) => {
                    self.opencode_status = format!("OpenCode stopped with error: {error}")
                }
            }
        } else {
            self.opencode_status = "Managed OpenCode is not running.".into();
        }
    }
    fn restart_managed_server(&mut self) {
        if self.managed_server.is_none() {
            self.opencode_status = "Managed OpenCode is not running.".into();
            return;
        }
        match ManagedServer::start(ManagedConfig::default()) {
            Ok(new_server) => {
                if let Some(mut old) = self.managed_server.take() {
                    let _ = old.stop();
                }
                self.managed_server = Some(new_server);
                self.opencode_status = format!("Restarted at {}", self.managed_server_url().unwrap_or_default());
            }
            Err(error) => {
                self.managed_server = None;
                self.opencode_status = format!("Restart failed: {error}");
            }
        }
    }
    fn refresh_opencode_usage(&mut self) {
        let client = if let Some(server) = &self.managed_server {
            Some((server.client().clone(), server.base_url().to_string()))
        } else {
            std::env::var("OPENCODE_URL")
                .ok()
                .filter(|url| !url.trim().is_empty())
                .map(|url| {
                    (
                        OpenCodeClient::new(&url, std::env::var("OPENCODE_PASSWORD").ok()),
                        url,
                    )
                })
        };
        let Some((client, _url)) = client else {
            self.opencode_limits = "No OpenCode server available (start managed mode or set OPENCODE_URL).".into();
            return;
        };
        match client.usage_limits() {
            Ok(limits) => {
                let mut text = String::new();
                if let Some(go) = limits.go {
                    text.push_str(&format!(
                        "Go rolling: {:.0}% (limited: {})\n",
                        go.rolling.percent, go.rolling.limited
                    ));
                    text.push_str(&format!(
                        "Go weekly: {:.0}% (limited: {})\n",
                        go.weekly.percent, go.weekly.limited
                    ));
                    text.push_str(&format!(
                        "Go monthly: {:.0}% (limited: {})",
                        go.monthly.percent, go.monthly.limited
                    ));
                } else {
                    text = "No usage limits returned.".into();
                }
                self.opencode_limits = text;
            }
            Err(error) => self.opencode_limits = format!("Error: {error}"),
        }
        if let Ok(models) = client.free_models() {
            self.opencode_limits
                .push_str(&format!("\nFree models: {}", models.len()));
        }
    }
    fn qwen_configured(&self) -> bool {
        let has_key = ["DASHSCOPE_API_KEY", "QWEN_API_KEY"]
            .iter()
            .any(|name| {
                std::env::var(name)
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false)
            });
        has_key
    }
}
impl eframe::App for OpenChatApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.reply_rx {
            loop {
                match rx.try_recv() {
                    Ok(event) => {
                        let done = matches!(&event, StreamEvent::Finished(_));
                        events.push(event);
                        if done {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        egui::TopBottomPanel::top("top_menu").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("openchat");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Settings").clicked() {
                        self.show_settings = !self.show_settings;
                    }
                });
            });
        });

        let mut finished = false;
        for event in events {
            match event {
                StreamEvent::Chunk(chunk) => {
                    if let Some(m) = self
                        .messages
                        .iter_mut()
                        .rev()
                        .find(|m| m.role == Role::Assistant)
                    {
                        m.body.push_str(&chunk)
                    }
                }
                StreamEvent::Finished(result) => {
                    if let Err(error) = result {
                        self.messages.push(Message {
                            role: Role::Assistant,
                            body: format!("Provider error: {error}"),
                        });
                    }
                    finished = true;
                }
            }
        }
        if finished || disconnected {
            if disconnected && !finished {
                self.messages.push(Message {
                    role: Role::Assistant,
                    body: "Provider error: response stream ended unexpectedly.".into(),
                });
            }
            self.pending = false;
            self.reply_rx = None;
            self.save_state();
        }
        if self.conversations.is_empty() {
            self.conversations = vec![
                Conversation {
                    id: 1,
                    title: "Welcome".into(),
                    preview: "Placeholder session".into(),
                    provider: ProviderChoice::Mock,
                    model_override: String::new(),
                    base_url_override: String::new(),
                    slop_law_enabled: true,
                    ask_user_enabled: false,
                },
                Conversation {
                    id: 2,
                    title: "Scratch".into(),
                    preview: "Second placeholder".into(),
                    provider: ProviderChoice::Mock,
                    model_override: String::new(),
                    base_url_override: String::new(),
                    slop_law_enabled: true,
                    ask_user_enabled: false,
                },
            ];
            self.skills = vec![Skill {
                name: "example-skill".into(),
                description: "Placeholder until skill discovery is wired into the UI.".into(),
            }];
        }
        if self.subagents.is_empty() {
            self.subagents = subagents::demo_agents();
        }
        let now = Instant::now();
        for agent in &mut self.subagents {
            agent.advance_demo(now);
        }
        self.settings_window(ctx);
        if self.settings.show_conversation_list {
            self.conversations_panel(ctx);
        }
        if self.settings.show_skills_panel {
            self.skills_panel(ctx);
        }
        self.chat_panel(ctx);
        if self.pending {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}
impl OpenChatApp {
    fn conversations_panel(&mut self, ctx: &egui::Context) {
        SidePanel::left("conversations")
            .resizable(true)
            .default_width(220.0)
            .show(ctx, |ui| {
                ui.heading("Chats");
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("New").clicked() {
                        let next_id =
                            self.conversations.iter().map(|c| c.id).max().unwrap_or(0) + 1;
                        let provider = match self.settings.default_provider.as_str() {
                            "openai" => ProviderChoice::OpenAICompat,
                            "qwen" => ProviderChoice::Qwen,
                            "opencode" => ProviderChoice::OpenCode,
                            _ => ProviderChoice::Mock,
                        };
                        self.conversations.push(Conversation {
                            id: next_id,
                            title: format!("Chat {}", next_id),
                            preview: "New conversation".into(),
                            provider,
                            model_override: String::new(),
                            base_url_override: String::new(),
                            slop_law_enabled: self.settings.slop_law_default,
                            ask_user_enabled: false,
                        });
                        self.select_conversation(next_id);
                    }
                    if ui.button("Delete").clicked() {
                        if let Some(selected) = self.selected {
                            self.conversations.retain(|c| c.id != selected);
                            self.messages.clear();
                            self.selected = self.conversations.first().map(|c| c.id);
                            self.save_state();
                        }
                    }
                });
                ui.add_enabled_ui(!self.pending, |ui| {
                    ScrollArea::vertical().show(ui, |ui| {
                        let selected = self.selected;
                        let ids: Vec<u64> = self.conversations.iter().map(|c| c.id).collect();
                        for id in ids {
                            let title = self
                                .conversations
                                .iter()
                                .find(|c| c.id == id)
                                .map(|c| c.title.clone())
                                .unwrap_or_default();
                            let preview = self
                                .conversations
                                .iter()
                                .find(|c| c.id == id)
                                .map(|c| c.preview.clone())
                                .unwrap_or_default();
                            if ui.selectable_label(selected == Some(id), &title).clicked() {
                                self.select_conversation(id);
                            }
                            ui.small(&preview);
                        }
                    });
                });
            });
    }
    fn skills_panel(&mut self, ctx: &egui::Context) {
        SidePanel::right("skills")
            .resizable(true)
            .default_width(260.0)
            .show(ctx, |ui| {
                ui.heading("Conversation provider");
                if let Some(c) = self
                    .conversations
                    .iter_mut()
                    .find(|c| Some(c.id) == self.selected)
                {
                    ui.radio_value(&mut c.provider, ProviderChoice::Mock, "Mock");
                    let configured = std::env::var("OPENCHAT_API_KEY")
                        .map(|k| !k.trim().is_empty())
                        .unwrap_or(false)
                        && (std::env::var("OPENCHAT_BASE_URL")
                            .map(|u| !u.trim().is_empty())
                            .unwrap_or(false)
                            || !c.base_url_override.trim().is_empty());
                    ui.add_enabled_ui(configured, |ui| {
                        ui.radio_value(
                            &mut c.provider,
                            ProviderChoice::OpenAICompat,
                            "OpenAI-compatible",
                        );
                    });
                    if !configured {
                        ui.small(
                            "Set OPENCHAT_API_KEY and OPENCHAT_BASE_URL, or enter a URL override.",
                        );
                    }
                    let qwen_configured = self.qwen_configured();
                    ui.add_enabled_ui(qwen_configured, |ui| {
                        ui.radio_value(&mut c.provider, ProviderChoice::Qwen, "Qwen (DashScope)");
                    });
                    if !qwen_configured {
                        ui.small("Set DASHSCOPE_API_KEY (or QWEN_API_KEY) to enable Qwen.");
                    }
                    let opencode_configured = self.managed_server.is_some()
                        || std::env::var("OPENCODE_URL")
                            .map(|u| !u.trim().is_empty())
                            .unwrap_or(false);
                    ui.add_enabled_ui(opencode_configured, |ui| {
                        ui.radio_value(&mut c.provider, ProviderChoice::OpenCode, "OpenCode");
                    });
                    if !opencode_configured {
                        ui.small(
                            "Start managed OpenCode in Settings → OpenCode, or set OPENCODE_URL.",
                        );
                    }
                    ui.label("Model override (optional)");
                    ui.add(
                        TextEdit::singleline(&mut c.model_override)
                            .hint_text("Use OPENCHAT_MODEL / QWEN_MODEL default"),
                    );
                    ui.label("Base URL override (optional)");
                    ui.add(
                        TextEdit::singleline(&mut c.base_url_override)
                            .hint_text("Use OPENCHAT_BASE_URL default"),
                    );
                } else {
                    ui.small("Select a conversation to configure its provider.");
                }
                ui.separator();
                ui.separator();
                ui.heading("Subagents");
                ui.small("Demo only — no real subagent orchestration is running.");
                for a in &self.subagents {
                    ui.group(|ui| {
                        ui.strong(a.name);
                        ui.small(a.current_step());
                    });
                }
                ui.heading("Work status");
                for a in &self.subagents {
                    ui.horizontal(|ui| {
                        ui.colored_label(egui::Color32::LIGHT_GREEN, "●");
                        ui.label(format!("{} — {}", a.name, a.current_step()));
                    });
                }
                ui.separator();
                ui.heading("Skills");
                for s in &self.skills {
                    ui.group(|ui| {
                        ui.strong(&s.name);
                        ui.small(&s.description);
                    });
                }
            });
    }
    fn chat_panel(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx,|ui|{
        if self.selected.is_none(){ui.vertical_centered(|ui|{ui.add_space(ui.available_height()*0.4);ui.weak("Select a conversation to begin.");});return;}
        if !self.selected_messages.is_empty(){ui.horizontal(|ui|{ui.strong(format!("{} selected",self.selected_messages.len()));if ui.button("Copy as Markdown").clicked(){let md=self.selected_messages.iter().filter_map(|&i|self.messages.get(i)).map(|m|format!("**{}**\n\n{}",role_label(m.role),m.body)).collect::<Vec<_>>().join("\n\n---\n\n");ui.output_mut(|o|o.copied_text=md);}
            if ui.button("Save as image (SVG)").clicked(){let text=self.selected_messages.iter().filter_map(|&i|self.messages.get(i)).map(|m|format!("{}: {}",role_label(m.role),m.body)).collect::<Vec<_>>().join("\n\n");match std::fs::write("openchat-selection.svg",transcript_svg(&text)){Ok(())=>self.saved_image=Some("Saved openchat-selection.svg".into()),Err(e)=>self.saved_image=Some(format!("Could not save image: {e}"))}}if ui.button("Clear").clicked(){self.selected_messages.clear();self.selection_anchor=None;}});if let Some(status)=&self.saved_image{ui.small(status);}}
        let mut ask_answer_submitted = false;
        let mut actions=Vec::new();let mut selected_answer=None;let ask_enabled=self.conversations.iter().find(|c|Some(c.id)==self.selected).map(|c|c.ask_user_enabled).unwrap_or(false);ScrollArea::vertical().auto_shrink(false).show(ui,|ui|{let mode=!self.selected_messages.is_empty();for(i,m)in self.messages.iter().enumerate(){if let Some(a)=message_row_with_asks(ui,m,i,self.selected_messages.contains(&i),mode,ask_enabled,!self.pending, &mut selected_answer){actions.push(a);}}});if let Some(answer)=selected_answer{self.draft=answer;ask_answer_submitted=true;}for a in actions{match a{SelectionAction::Select(i)=>{self.selected_messages=vec![i];self.selection_anchor=Some(i)},SelectionAction::ToHere(i)=>{let a=self.selection_anchor.unwrap_or(i);self.selected_messages=(a.min(i)..=a.max(i)).collect()},SelectionAction::Toggle(i,shift)=>if shift{let a=self.selection_anchor.unwrap_or(i);self.selected_messages=(a.min(i)..=a.max(i)).collect()}else if self.selected_messages.contains(&i){self.selected_messages.retain(|&x|x!=i)}else{self.selected_messages.push(i);self.selection_anchor=Some(i)}}}
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center),|ui|{ui.separator();
            ui.horizontal(|ui|{if ui.button("Lint slop").clicked(){self.run_slop_lint();}if let Some(report)=&self.lint_output{ui.small(report);}});
            let slop_law_changed = ui.horizontal(|ui| {
                self.conversations
                    .iter_mut()
                    .find(|c| Some(c.id) == self.selected)
                    .map(|conversation| {
                        ui.checkbox(&mut conversation.slop_law_enabled, "Slop Law")
                            .on_hover_text("When enabled, prepends the Slop Law anti-slop system prompt to messages sent in this conversation.")
                            .changed()
                    })
                    .unwrap_or(false)
            }).inner;
            if slop_law_changed {
                self.save_state();
            }
            let ask_user_changed = ui.horizontal(|ui| {
                self.conversations.iter_mut().find(|c| Some(c.id) == self.selected)
                    .map(|conversation| ui.checkbox(&mut conversation.ask_user_enabled, "Ask me")
                        .on_hover_text("Allow the assistant to ask a clarification using <!-- ask: question? | option A | option B -->.")
                        .changed()).unwrap_or(false)
            }).inner;
            if ask_user_changed { self.save_state(); }
            ui.horizontal(|ui|{let response=ui.add(TextEdit::multiline(&mut self.draft).hint_text("Type a message… pasted and quoted lines remain editable").desired_rows(3).desired_width(ui.available_width()-80.0));let send=ui.button("Send");let submitted=ask_answer_submitted||send.clicked()||(response.lost_focus()&&ui.input(|i|i.key_pressed(egui::Key::Enter)));if submitted&&!self.draft.trim().is_empty()&&!self.pending{
            let body=display_draft(&self.draft);self.messages.push(Message{role:Role::User,body:body.clone()});if let Some(c)=self.conversations.iter_mut().find(|c|Some(c.id)==self.selected){c.preview=body.clone();}self.draft.clear();
            let mut messages=self.messages.iter().map(|m|ProviderMessage{role:match m.role{Role::User=>"user",Role::Assistant=>"assistant",Role::System=>"system"}.into(),content:m.body.clone()}).collect::<Vec<_>>();
            let(choice,model,url,slop_law_enabled,ask_user_enabled)=match self.conversations.iter().find(|c|Some(c.id)==self.selected){Some(c)=>(c.provider,c.model_override.clone(),c.base_url_override.clone(),c.slop_law_enabled,c.ask_user_enabled),None=>return};
            if slop_law_enabled {
                messages.insert(0, ProviderMessage { role: "system".into(), content: slop_law_prompt() });
            }
            if ask_user_enabled {
                messages.insert(0, ProviderMessage { role: "system".into(), content: ask_user_prompt() });
            }
            let url_override=if url.trim().is_empty(){nonempty(&self.settings.openai_base_url)}else{nonempty(&url)};let model_override=if model.trim().is_empty(){nonempty(&self.settings.openai_model)}else{nonempty(&model)};let managed_url=self.managed_server_url();let provider:Result<Box<dyn Provider>,String>=match choice{ProviderChoice::Mock=>Ok(Box::new(MockProvider)),ProviderChoice::OpenAICompat=>OpenAICompatProvider::from_env_with_overrides(url_override,model_override).map(|p|Box::new(p)as Box<dyn Provider>).ok_or_else(||"OpenAI-compatible provider is not configured (set OPENCHAT_API_KEY and a base URL).".into()),ProviderChoice::Qwen=>QwenProvider::from_env_with_overrides(url_override,model_override).map(|p|Box::new(p)as Box<dyn Provider>).ok_or_else(||"Qwen provider is not configured (set DASHSCOPE_API_KEY or QWEN_API_KEY).".into()),ProviderChoice::OpenCode=>{let provider=OpenCodeProvider::from_env().or_else(||managed_url.as_deref().map(|url|OpenCodeProvider::new(url,std::env::var("OPENCODE_PASSWORD").ok())));provider.map(|p|Box::new(p)as Box<dyn Provider>).ok_or_else(||"OpenCode provider is not configured (set OPENCODE_URL or start managed mode in Settings).".into())}};let provider=match provider{Ok(p)=>p,Err(e)=>{self.messages.push(Message{role:Role::Assistant,body:format!("Provider error: {e}")});return}};self.messages.push(Message{role:Role::Assistant,body:String::new()});let(tx,rx)=mpsc::channel();self.reply_rx=Some(rx);self.pending=true;self.save_state();std::thread::spawn(move||{let result=provider.stream(&messages,&mut|chunk|{let _=tx.send(StreamEvent::Chunk(chunk.to_string()));});let _=tx.send(StreamEvent::Finished(result));});}
            if self.pending{ui.spinner();ui.small("Receiving reply…");}if send.clicked(){response.request_focus();}});
            ui.horizontal(|ui|{ui.add(TextEdit::singleline(&mut self.attachment_entry).hint_text("File path to attach"));if ui.button("Add file").clicked(){self.insert_attachment("file");}if ui.button("Add image").clicked(){self.insert_attachment("image");}});
            let mut remove=None;ui.horizontal_wrapped(|ui|{for(kind,segment)in composer_segments(&self.draft){if let Some(kind)=kind{let label=segment.rsplit('/').next().unwrap_or(&segment);ui.group(|ui|{ui.horizontal(|ui|{ui.label(format!("{} {label}",if kind=="image"{"🖼"}else{"📎"}));if ui.small_button("×").clicked(){remove=Some(format!("[[{kind}:{segment}]]"));} })});}else{ui.label(segment);}}});if let Some(token)=remove{self.draft=self.draft.replacen(&token,"",1);}
        });
    });
    }
}
fn nonempty(s: &str) -> Option<&str> {
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}
fn role_label(r: Role) -> &'static str {
    match r {
        Role::User => "You",
        Role::Assistant => "Assistant",
        Role::System => "System",
    }
}
#[derive(Debug, PartialEq)]
struct AskQuestion { question: String, options: Vec<String> }

fn ask_user_prompt() -> String {
    "Interactive clarification: When you need user input before continuing, emit a single-line HTML comment in exactly this format: <!-- ask: question? | option A | option B | option C -->. Use 2-5 concise options, do not wrap it in a code fence, and do not emit it unless a choice is genuinely needed. Continue only after the user's answer.".into()
}

fn parse_ask_blocks(text: &str) -> (String, Vec<AskQuestion>) {
    let mut visible = String::new();
    let mut questions = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<!-- ask:") {
        visible.push_str(&rest[..start]);
        let after = &rest[start + "<!-- ask:".len()..];
        let Some(end) = after.find("-->") else { return (visible, questions) };
        let content = &after[..end];
        let mut parts = content.split('|').map(str::trim);
        let question = parts.next().unwrap_or_default();
        let options = parts.map(str::to_string).filter(|o| !o.is_empty()).collect::<Vec<_>>();
        if !question.is_empty() && !options.is_empty() {
            questions.push(AskQuestion { question: question.to_string(), options });
        } else {
            visible.push_str(&rest[start..start + "<!-- ask:".len() + end + 3]);
        }
        rest = &after[end + 3..];
    }
    visible.push_str(rest);
    (visible.trim().to_string(), questions)
}

fn message_row_with_asks(
    ui: &mut Ui, m: &Message, index: usize, selected: bool, selection_mode: bool,
    ask_enabled: bool, answer_enabled: bool, selected_answer: &mut Option<String>,
) -> Option<SelectionAction> {
    if m.role != Role::Assistant || !ask_enabled {
        return message_row(ui, m, index, selected, selection_mode);
    }
    let (visible, questions) = parse_ask_blocks(&m.body);
    let display = Message { role: m.role, body: visible };
    let action = message_row(ui, &display, index, selected, selection_mode);
    for ask in questions {
        ui.group(|ui| {
            ui.strong(&ask.question);
            ui.horizontal_wrapped(|ui| {
                for option in &ask.options {
                    if ui.add_enabled(answer_enabled, egui::Button::new(option)).clicked() && selected_answer.is_none() {
                        *selected_answer = Some(format!("Question: {}\nAnswer: {}", ask.question, option));
                    }
                }
            });
        });
    }
    action
}

fn message_row(
    ui: &mut Ui,
    m: &Message,
    index: usize,
    selected: bool,
    selection_mode: bool,
) -> Option<SelectionAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        if selection_mode {
            let mut checked = selected;
            if ui.checkbox(&mut checked, "").clicked() {
                action = Some(SelectionAction::Toggle(
                    index,
                    ui.input(|i| i.modifiers.shift),
                ));
            }
        }
        let response = match m.role {
            Role::System => ui.small(m.body.clone()),
            Role::User => ui.add_sized(
                [ui.available_width() * 0.75, 0.0],
                egui::Label::new(
                    egui::RichText::new(m.body.clone())
                        .background_color(theme::ACCENT.gamma_multiply(0.2)),
                )
                .sense(egui::Sense::click()),
            ),
            Role::Assistant => ui.add_sized(
                [ui.available_width() * 0.75, 0.0],
                egui::Label::new(
                    egui::RichText::new(m.body.clone()).background_color(theme::PANEL),
                )
                .sense(egui::Sense::click()),
            ),
        };
        response.context_menu(|ui| {
            if ui.button("Select").clicked() {
                action = Some(SelectionAction::Select(index));
                ui.close_menu();
            }
            if ui.button("Select to here").clicked() {
                action = Some(SelectionAction::ToHere(index));
                ui.close_menu();
            }
        });
    });
    ui.add_space(4.0);
    action
}
fn composer_segments(text: &str) -> Vec<(Option<&'static str>, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        let f = rest.find("[[file:").map(|i| (i, "file", 7));
        let im = rest.find("[[image:").map(|i| (i, "image", 8));
        let next = match (f, im) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some((start, kind, len)) = next else {
            break;
        };
        if start > 0 {
            out.push((None, rest[..start].into()));
        }
        let after = &rest[start + len..];
        if let Some(end) = after.find("]]") {
            out.push((Some(kind), after[..end].into()));
            rest = &after[end + 2..];
        } else {
            out.push((None, rest[start..].into()));
            return out;
        }
    }
    if !rest.is_empty() {
        out.push((None, rest.into()));
    }
    out
}
fn display_draft(text: &str) -> String {
    let mut result = text.to_string();
    for (kind, path) in composer_segments(text)
        .into_iter()
        .filter_map(|(k, v)| k.map(|k| (k, v)))
    {
        let label = path.rsplit('/').next().unwrap_or(&path);
        result = result.replace(
            &format!("[[{kind}:{path}]]"),
            &format!("[Attachment: {label}]"),
        );
    }
    result.trim().into()
}
fn transcript_svg(text: &str) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let lines = escaped.split('\n').collect::<Vec<_>>();
    let height = (lines.len().max(1) * 24 + 40).min(12000);
    let nodes=lines.iter().enumerate().map(|(i,line)|format!("<text x=\"24\" y=\"{}\" font-family=\"sans-serif\" font-size=\"16\" fill=\"#20242b\">{line}</text>",32+i*24)).collect::<String>();
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"900\" height=\"{height}\"><rect width=\"100%\" height=\"100%\" fill=\"#fff\"/>{nodes}</svg>")
}

impl OpenChatApp {
    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = self.show_settings;
        let mut save_needed = false;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(true)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        for (index, label) in [
                            "General",
                            "Appearance",
                            "Providers",
                            "Chat",
                            "Sessions",
                            "Shortcuts",
                            "OpenCode",
                            "About",
                        ]
                        .iter()
                        .enumerate()
                        {
                            if ui.selectable_label(self.settings_selected == index, *label).clicked() {
                                self.settings_selected = index;
                            }
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| match self.settings_selected {
                        0 => {
                            ui.heading("General");
                            ui.label("openchat desktop client");
                            ui.small("Settings are stored in openchat-settings.json.");
                            ui.small("Conversation state is stored in openchat-state.json.");
                            if ui.button("Reset conversation state").clicked() {
                                self.conversations.clear();
                                self.messages.clear();
                                self.selected = None;
                                let _ = std::fs::remove_file(persist::DEFAULT_PATH);
                                self.save_state();
                            }
                        }
                        1 => {
                            ui.heading("Appearance");
                            ui.add(egui::Slider::new(&mut self.settings.font_size, 12.0..=20.0).text("Font size"));
                            if ui.button("Apply font size").clicked() {
                                save_needed = true;
                            }
                            ui.checkbox(&mut self.settings.show_conversation_list, "Show conversation list");
                            ui.checkbox(&mut self.settings.show_skills_panel, "Show skills panel");
                            ui.small("Tokyo Night is the current theme.");
                        }
                        2 => {
                            ui.heading("Providers");
                            ui.label("OpenAI-compatible: OPENCHAT_API_KEY, OPENCHAT_BASE_URL, OPENCHAT_MODEL");
                            ui.label("Qwen (DashScope): DASHSCOPE_API_KEY or QWEN_API_KEY,");
                            ui.label("  optional QWEN_MODEL (default qwen-plus), QWEN_BASE_URL");
                            ui.label("OpenCode: managed mode (below) or OPENCODE_URL, OPENCODE_PASSWORD");
                            ui.small("Environment variables are read at runtime.");
                            ui.separator();
                            ui.label("Global OpenAI base URL override");
                            ui.text_edit_singleline(&mut self.settings.openai_base_url);
                            ui.label("Global OpenAI model override");
                            ui.text_edit_singleline(&mut self.settings.openai_model);
                            ui.label("Default provider for new chats");
                            egui::ComboBox::from_label("")
                                .selected_text(&self.settings.default_provider)
                                .show_ui(ui, |ui| {
                                    for value in ["mock", "openai", "qwen", "opencode"] {
                                        ui.selectable_value(
                                            &mut self.settings.default_provider,
                                            value.to_string(),
                                            value,
                                        );
                                    }
                                });
                            if ui.button("Save provider settings").clicked() {
                                save_needed = true;
                            }
                        }
                        3 => {
                            ui.heading("Chat");
                            if ui
                                .checkbox(&mut self.settings.slop_law_default, "Enable Slop Law by default")
                                .changed()
                            {
                                save_needed = true;
                            }
                            ui.checkbox(&mut self.settings.show_conversation_list, "Show conversation list");
                            ui.checkbox(&mut self.settings.show_skills_panel, "Show skills panel");
                            if ui.button("Save").clicked() {
                                save_needed = true;
                            }
                        }
                        4 => {
                            ui.heading("Sessions");
                            ui.label(format!("Conversations: {}", self.conversations.len()));
                            ui.label(format!("Messages: {}", self.messages.len()));
                            if self.settings.confirm_clear_conversations {
                                if ui.button("Clear all conversations").clicked() {
                                    self.conversations.clear();
                                    self.messages.clear();
                                    self.selected = None;
                                    self.save_state();
                                }
                            } else if ui.button("Clear all conversations").clicked() {
                                self.conversations.clear();
                                self.messages.clear();
                                self.selected = None;
                                self.save_state();
                            }
                            ui.checkbox(
                                &mut self.settings.confirm_clear_conversations,
                                "Confirm before clearing",
                            );
                        }
                        5 => {
                            ui.heading("Shortcuts");
                            ui.label("Enter: send message");
                            ui.label("Shift+Enter: new line");
                            ui.label("Ctrl/Cmd+K: (reserved)");
                        }
                        6 => {
                            ui.heading("OpenCode");
                            ui.small("Managed mode launches and supervises a local `opencode serve`");
                            ui.small("process for you. Attach mode connects to a server you start");
                            ui.small("yourself and expose via OPENCODE_URL.");
                            ui.separator();
                            let running = self.managed_server.is_some();
                            ui.strong("Managed OpenCode server");
                            ui.small("Launch, supervise and health-check OpenCode automatically.");
                            let mut desired = running;
                            if ui
                                .add(egui::Checkbox::new(&mut desired, "Run managed server"))
                                .changed()
                            {
                                if desired && !running {
                                    self.start_managed_server();
                                } else if !desired && running {
                                    self.stop_managed_server();
                                }
                            }
                            ui.horizontal(|ui| {
                                if running {
                                    ui.colored_label(egui::Color32::LIGHT_GREEN, "●");
                                    ui.label(if self.opencode_status.is_empty() {
                                        "Running".to_string()
                                    } else {
                                        self.opencode_status.clone()
                                    });
                                } else {
                                    ui.colored_label(egui::Color32::GRAY, "○");
                                    ui.label(if self.opencode_status.is_empty() {
                                        "Stopped".to_string()
                                    } else {
                                        self.opencode_status.clone()
                                    });
                                }
                            });
                            if let Some(url) = self.managed_server_url() {
                                ui.monospace(&url);
                            }
                            ui.horizontal(|ui| {
                                if ui.button("Restart").clicked() {
                                    self.restart_managed_server();
                                }
                                if ui.button("Stop").clicked() {
                                    self.stop_managed_server();
                                }
                            });
                            ui.separator();
                            ui.strong("Usage");
                            if ui.button("Refresh OpenCode usage limits").clicked() {
                                self.refresh_opencode_usage();
                            }
                            if !self.opencode_limits.is_empty() {
                                ui.monospace(&self.opencode_limits);
                            }
                            ui.separator();
                            ui.small("Attach mode environment variables:");
                            ui.monospace("OPENCODE_URL, OPENCODE_PASSWORD");
                        }
                        7 => {
                            ui.heading("About");
                            ui.label("openchat");
                            ui.label("Rust + egui desktop client");
                            ui.small("Tokyo Night theme");
                        }
                        _ => {}
                    });
                });
            });
        self.show_settings = open;
        if save_needed {
            self.save_settings();
        }
    }
}

impl Drop for OpenChatApp {
    fn drop(&mut self) {
        // ManagedServer's own Drop kills and reaps the opencode process.
        if let Some(mut server) = self.managed_server.take() {
            let _ = server.stop();
        }
    }
}

#[cfg(test)]
mod ask_tests {
    use super::*;

    #[test]
    fn parses_multiple_and_incomplete_ask_blocks() {
        let (visible, asks) = parse_ask_blocks("Before <!-- ask: Pick? | A | B --> middle <!-- ask: Next? | C");
        assert_eq!(visible, "Before  middle");
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].options, vec!["A", "B"]);
    }
}
