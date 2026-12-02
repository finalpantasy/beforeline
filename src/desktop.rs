use crate::cockpit::{
    self, BACKGROUND as INK, EDGE, ELEVATED as PANEL_HI, PANEL, PAPER, SOFT, TEAL, VIOLET,
};
use anyhow::Result;
use beforeline::{
    Answer, Change, ChangeKind, ContentPreview, DiffLine, LineKind, Monitor, Review, Snapshot,
    SnapshotSummary, Vault, ask, compare, preview, restore,
};
use eframe::{egui, egui_wgpu};
use egui::{Color32, RichText, Sense, Stroke, StrokeKind, vec2};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};
use tempfile::TempDir;

const GOLD: Color32 = Color32::from_rgb(248, 190, 116);
const ROSE: Color32 = Color32::from_rgb(248, 125, 145);
const BLUE: Color32 = Color32::from_rgb(131, 177, 245);
const GREEN_BG: Color32 = Color32::from_rgb(23, 62, 54);
const RED_BG: Color32 = Color32::from_rgb(68, 37, 47);

type CaptureOutcome = Arc<OnceLock<std::result::Result<(), String>>>;
type Compared = (Option<Snapshot>, Snapshot, Vec<Change>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreviewKey {
    epoch: u64,
    before_id: Option<String>,
    after_id: String,
    index: usize,
}

enum WorkerEvent {
    VaultReady {
        epoch: u64,
        result: std::result::Result<(Vault, Option<TempDir>), String>,
    },
    History {
        epoch: u64,
        result: std::result::Result<Vec<SnapshotSummary>, String>,
    },
    Pair {
        epoch: u64,
        before_id: Option<String>,
        after_id: String,
        result: std::result::Result<Compared, String>,
    },
    Checkpoint {
        epoch: u64,
        result: std::result::Result<(Option<SnapshotSummary>, Vec<SnapshotSummary>), String>,
    },
    Preview {
        key: PreviewKey,
        result: std::result::Result<ContentPreview, String>,
    },
    Restore {
        epoch: u64,
        result: std::result::Result<beforeline::RestoreSummary, String>,
    },
    Assistant {
        epoch: u64,
        result: std::result::Result<Answer, String>,
    },
    Voice {
        epoch: u64,
        result: std::result::Result<(), String>,
    },
}

struct BeforelineApp {
    vault: Option<Vault>,
    root_name: String,
    history: Vec<SnapshotSummary>,
    before_id: Option<String>,
    after_id: Option<String>,
    before_snapshot: Option<Snapshot>,
    after_snapshot: Option<Snapshot>,
    changes: Vec<Change>,
    selected_change: Option<usize>,
    query: String,
    change_filter: Option<ChangeKind>,
    row_filter: Option<(String, Option<ChangeKind>)>,
    visible_changes: Vec<usize>,
    preview_key: Option<PreviewKey>,
    content_preview: Option<ContentPreview>,
    preview_loading: bool,
    monitor: Option<Monitor>,
    workers_tx: Sender<WorkerEvent>,
    workers_rx: Receiver<WorkerEvent>,
    pending_workers: usize,
    epoch: u64,
    switching: bool,
    busy_action: Option<&'static str>,
    demo_fixtures: Vec<TempDir>,
    notice: Option<(String, bool)>,
    assistant_visible: bool,
    assistant_focus: bool,
    assistant_input: String,
    assistant_question: String,
    assistant_answer: Option<std::result::Result<Answer, String>>,
    assistant_pending: bool,
    speaking: bool,
    motion: bool,
    phase: f32,
    capture: Option<PathBuf>,
    capture_outcome: Option<CaptureOutcome>,
    capture_frames: u16,
    capture_stable_frames: u8,
    capture_requested: bool,
}

pub fn run(vault: Option<Vault>, capture: Option<PathBuf>, assistant_visible: bool) -> Result<()> {
    let capture_outcome = capture.as_ref().map(|_| Arc::new(OnceLock::new()));
    let outcome_handle = capture_outcome.clone();
    let mut wgpu_options = egui_wgpu::WgpuConfiguration::default();
    if cfg!(target_os = "windows")
        && egui_wgpu::wgpu::Backends::from_env().is_none()
        && let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup
    {
        setup.instance_descriptor.backends = egui_wgpu::wgpu::Backends::DX12;
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1500.0, 980.0])
            .with_min_inner_size([1050.0, 690.0])
            .with_icon(cockpit::window_icon()?),
        ..Default::default()
    };
    eframe::run_native(
        "Beforeline — Local File History",
        options,
        Box::new(move |context| {
            Ok(Box::new(BeforelineApp::new(
                context,
                vault,
                capture,
                outcome_handle,
                assistant_visible,
            )))
        }),
    )
    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    if let Some(outcome) = capture_outcome {
        match outcome.get() {
            Some(Ok(())) => {}
            Some(Err(error)) => anyhow::bail!(error.clone()),
            None => anyhow::bail!("The window closed before the screenshot was saved."),
        }
    }
    Ok(())
}

impl BeforelineApp {
    fn new(
        context: &eframe::CreationContext<'_>,
        vault: Option<Vault>,
        capture: Option<PathBuf>,
        capture_outcome: Option<CaptureOutcome>,
        assistant_visible: bool,
    ) -> Self {
        context.egui_ctx.set_style(style());
        cockpit::install_fonts(&context.egui_ctx);
        let (workers_tx, workers_rx) = mpsc::channel();
        let mut app = Self {
            vault: None,
            root_name: String::new(),
            history: Vec::new(),
            before_id: None,
            after_id: None,
            before_snapshot: None,
            after_snapshot: None,
            changes: Vec::new(),
            selected_change: None,
            query: String::new(),
            change_filter: None,
            row_filter: None,
            visible_changes: Vec::new(),
            preview_key: None,
            content_preview: None,
            preview_loading: false,
            monitor: None,
            workers_tx,
            workers_rx,
            pending_workers: 0,
            epoch: 0,
            switching: false,
            busy_action: None,
            demo_fixtures: Vec::new(),
            notice: None,
            assistant_visible,
            assistant_focus: false,
            assistant_input: String::new(),
            assistant_question: String::new(),
            assistant_answer: None,
            assistant_pending: false,
            speaking: false,
            motion: true,
            phase: 3.0,
            capture,
            capture_outcome,
            capture_frames: 0,
            capture_stable_frames: 0,
            capture_requested: false,
        };
        if let Some(vault) = vault {
            app.activate_vault(vault);
        }
        app
    }

    fn activate_vault(&mut self, vault: Vault) {
        self.root_name = display_name(vault.root());
        self.vault = Some(vault);
        self.history.clear();
        self.before_id = None;
        self.after_id = None;
        self.before_snapshot = None;
        self.after_snapshot = None;
        self.changes.clear();
        self.selected_change = None;
        self.content_preview = None;
        self.preview_key = None;
        self.preview_loading = false;
        self.busy_action = Some("Loading checkpoint history");
        self.load_history();
    }

    fn begin_vault_switch(&mut self, label: &'static str) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.monitor = None;
        self.vault = None;
        self.root_name.clear();
        self.history.clear();
        self.before_id = None;
        self.after_id = None;
        self.before_snapshot = None;
        self.after_snapshot = None;
        self.changes.clear();
        self.selected_change = None;
        self.content_preview = None;
        self.preview_key = None;
        self.preview_loading = false;
        self.switching = true;
        self.busy_action = Some(label);
        self.assistant_input.clear();
        self.assistant_question.clear();
        self.assistant_answer = None;
        self.assistant_pending = false;
        self.speaking = false;
        self.epoch
    }

    fn start_open_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Open a Beforeline vault")
            .pick_folder()
        else {
            return;
        };
        let epoch = self.begin_vault_switch("Opening vault");
        let tx = self.workers_tx.clone();
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = Vault::open(&path)
                .map(|vault| (vault, None))
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::VaultReady { epoch, result });
        });
    }

    fn start_create_dialog(&mut self) {
        let Some(root) = rfd::FileDialog::new()
            .set_title("Choose the folder to protect")
            .pick_folder()
        else {
            return;
        };
        let default_name = format!("{}.beforeline", display_name(&root));
        let Some(vault_path) = rfd::FileDialog::new()
            .set_title("Choose where to create the Beforeline vault")
            .set_file_name(default_name)
            .save_file()
        else {
            return;
        };
        if paths_overlap(&root, &vault_path) {
            self.set_notice(
                "The vault must be outside the folder it protects. Choose another location.",
                true,
            );
            return;
        }
        let epoch = self.begin_vault_switch("Creating vault");
        let tx = self.workers_tx.clone();
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = Vault::create(&vault_path, &root)
                .map(|vault| (vault, None))
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::VaultReady { epoch, result });
        });
    }

    fn start_demo(&mut self) {
        let epoch = self.begin_vault_switch("Preparing the demo archive");
        let tx = self.workers_tx.clone();
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = crate::demo::create()
                .map(|(fixture, vault)| (vault, Some(fixture)))
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::VaultReady { epoch, result });
        });
    }

    fn load_history(&mut self) {
        let Some(vault) = self.vault.clone() else {
            return;
        };
        let epoch = self.epoch;
        let tx = self.workers_tx.clone();
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = vault.history().map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::History { epoch, result });
        });
    }

    fn load_pair(&mut self) {
        self.row_filter = None;
        let (Some(vault), Some(after_id)) = (self.vault.clone(), self.after_id.clone()) else {
            self.before_snapshot = None;
            self.after_snapshot = None;
            self.changes.clear();
            return;
        };
        let before_id = self.before_id.clone();
        let epoch = self.epoch;
        self.before_snapshot = None;
        self.after_snapshot = None;
        self.changes.clear();
        self.selected_change = None;
        self.content_preview = None;
        self.preview_key = None;
        self.preview_loading = false;
        self.busy_action = Some("Opening checkpoints");
        let tx = self.workers_tx.clone();
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = (|| {
                let before = before_id
                    .as_deref()
                    .map(|id| vault.snapshot(id))
                    .transpose()?;
                let after = vault.snapshot(&after_id)?;
                let changes = match &before {
                    Some(before) => compare(before, &after),
                    None => compare(&empty_snapshot(), &after),
                };
                anyhow::Ok((before, after, changes))
            })()
            .map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::Pair {
                epoch,
                before_id,
                after_id,
                result,
            });
        });
    }

    fn request_preview(&mut self) {
        let (Some(vault), Some(after_id), Some(index), Some(after)) = (
            self.vault.clone(),
            self.after_id.clone(),
            self.selected_change,
            self.after_snapshot.as_ref(),
        ) else {
            self.content_preview = None;
            self.preview_key = None;
            self.preview_loading = false;
            return;
        };
        let Some(change) = self.changes.get(index).cloned() else {
            return;
        };
        let before = self.before_snapshot.as_ref();
        let before_path = change.before_path.as_deref().unwrap_or(&change.path);
        let before_record = before
            .and_then(|snapshot| snapshot.files.get(before_path))
            .cloned();
        let after_record = after.files.get(&change.path).cloned();
        if before_record.is_none() && after_record.is_none() {
            self.content_preview = Some(ContentPreview::Unavailable(
                "This change does not contain a file on either side.".to_owned(),
            ));
            self.preview_loading = false;
            return;
        }
        let key = PreviewKey {
            epoch: self.epoch,
            before_id: self.before_id.clone(),
            after_id,
            index,
        };
        self.preview_key = Some(key.clone());
        self.content_preview = None;
        self.preview_loading = true;
        let tx = self.workers_tx.clone();
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = preview(&vault, before_record.as_ref(), after_record.as_ref())
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::Preview { key, result });
        });
    }

    fn begin_checkpoint(&mut self) {
        let Some(vault) = self.vault.clone() else {
            return;
        };
        if self.busy_action.is_some() {
            return;
        }
        let epoch = self.epoch;
        let tx = self.workers_tx.clone();
        self.busy_action = Some("Saving checkpoint");
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = (|| {
                let checkpoint = vault.checkpoint("Manual checkpoint", true)?;
                let history = vault.history()?;
                anyhow::Ok((checkpoint, history))
            })()
            .map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::Checkpoint { epoch, result });
        });
    }

    fn begin_restore(&mut self, paths: Vec<String>) {
        let (Some(vault), Some(snapshot)) = (self.vault.clone(), self.before_snapshot.clone())
        else {
            self.set_notice("Choose an earlier checkpoint before restoring.", true);
            return;
        };
        if self.busy_action.is_some() {
            return;
        }
        let Some(parent) = rfd::FileDialog::new()
            .set_title("Choose a parent folder for the recovered copy")
            .pick_folder()
        else {
            return;
        };
        let epoch = self.epoch;
        let tx = self.workers_tx.clone();
        self.busy_action = Some("Restoring to a new folder");
        self.pending_workers += 1;
        thread::spawn(move || {
            let result =
                restore(&vault, &snapshot, &parent, &paths).map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::Restore { epoch, result });
        });
    }

    fn process_worker_events(&mut self) {
        while let Ok(event) = self.workers_rx.try_recv() {
            self.pending_workers = self.pending_workers.saturating_sub(1);
            match event {
                WorkerEvent::VaultReady { epoch, result } if epoch == self.epoch => {
                    self.switching = false;
                    self.busy_action = None;
                    match result {
                        Ok((vault, fixture)) => {
                            if let Some(fixture) = fixture {
                                self.demo_fixtures.push(fixture);
                            }
                            self.activate_vault(vault);
                            self.set_notice(
                                "Vault opened. Your watched folder stays unchanged.",
                                false,
                            );
                        }
                        Err(error) => {
                            self.set_notice(&format!("Could not open vault: {error}"), true)
                        }
                    }
                }
                WorkerEvent::History { epoch, result } if epoch == self.epoch => {
                    self.busy_action = None;
                    match result {
                        Ok(history) => {
                            let choose_latest_pair = self.after_id.is_none();
                            self.history = history;
                            let after_valid = self
                                .after_id
                                .as_ref()
                                .is_some_and(|id| self.history.iter().any(|item| &item.id == id));
                            let before_valid = self
                                .before_id
                                .as_ref()
                                .is_none_or(|id| self.history.iter().any(|item| &item.id == id));
                            if !after_valid {
                                self.after_id = self.history.first().map(|item| item.id.clone());
                            }
                            if !before_valid || self.before_id == self.after_id {
                                self.before_id = self.history.get(1).map(|item| item.id.clone());
                            }
                            if choose_latest_pair {
                                self.after_id = self.history.first().map(|item| item.id.clone());
                                self.before_id = self.history.get(1).map(|item| item.id.clone());
                            }
                            if self.history.is_empty() {
                                self.after_id = None;
                                self.before_id = None;
                            }
                            self.load_pair();
                        }
                        Err(error) => self.set_notice(
                            &format!("Could not read checkpoint history: {error}"),
                            true,
                        ),
                    }
                }
                WorkerEvent::Pair {
                    epoch,
                    before_id,
                    after_id,
                    result,
                } if epoch == self.epoch
                    && self.before_id == before_id
                    && self.after_id.as_deref() == Some(after_id.as_str()) =>
                {
                    self.busy_action = None;
                    match result {
                        Ok((before, after, changes)) => {
                            self.changes = changes;
                            self.row_filter = None;
                            self.before_snapshot = before;
                            self.after_snapshot = Some(after);
                            self.selected_change = self
                                .changes
                                .iter()
                                .position(|change| change.kind == ChangeKind::Modified)
                                .or_else(|| (!self.changes.is_empty()).then_some(0));
                            self.request_preview();
                            if self.assistant_question.is_empty() && self.assistant_visible {
                                self.ask_prompt("What changed?".into());
                            }
                        }
                        Err(error) => {
                            self.before_snapshot = None;
                            self.after_snapshot = None;
                            self.set_notice(
                                &format!("Could not compare checkpoints: {error}"),
                                true,
                            );
                        }
                    }
                }
                WorkerEvent::Checkpoint { epoch, result } if epoch == self.epoch => {
                    self.busy_action = None;
                    match result {
                        Ok((checkpoint, history)) => {
                            self.history = history;
                            self.after_id = checkpoint
                                .as_ref()
                                .map(|summary| summary.id.clone())
                                .or_else(|| self.history.first().map(|item| item.id.clone()));
                            self.before_id = self.history.iter().find_map(|item| {
                                (Some(&item.id) != self.after_id.as_ref()).then(|| item.id.clone())
                            });
                            self.set_notice(
                                if checkpoint.is_some() {
                                    "Checkpoint saved. The timeline is up to date."
                                } else {
                                    "No file changes were found. The latest checkpoint is unchanged."
                                },
                                false,
                            );
                            self.load_pair();
                        }
                        Err(error) => self.set_notice(&format!("Checkpoint failed: {error}"), true),
                    }
                }
                WorkerEvent::Preview { key, result } if self.preview_key.as_ref() == Some(&key) => {
                    self.preview_loading = false;
                    match result {
                        Ok(preview) => self.content_preview = Some(preview),
                        Err(error) => {
                            self.content_preview = Some(ContentPreview::Unavailable(format!(
                                "Could not read file preview: {error}"
                            )))
                        }
                    }
                }
                WorkerEvent::Restore { epoch, result } if epoch == self.epoch => {
                    self.busy_action = None;
                    match result {
                        Ok(summary) => {
                            self.set_notice(
                                &format!(
                                    "Recovered {} file{} ({}) to {}. The source folder was not changed.",
                                    summary.files,
                                    if summary.files == 1 { "" } else { "s" },
                                    format_bytes(summary.bytes),
                                    display_name(&summary.path),
                                ),
                                false,
                            );
                        }
                        Err(error) => self.set_notice(&format!("Restore failed: {error}"), true),
                    }
                }
                WorkerEvent::Assistant { epoch, result } if epoch == self.epoch => {
                    self.assistant_pending = false;
                    self.assistant_answer = Some(result);
                }
                WorkerEvent::Voice { epoch, result } if epoch == self.epoch => {
                    self.speaking = false;
                    if let Err(error) = result {
                        self.set_notice(&error, true);
                    }
                }
                _ => {}
            }
        }
    }

    fn poll_monitor(&mut self) {
        let mut refresh = false;
        let mut errors = Vec::new();
        if let Some(monitor) = self.monitor.as_ref() {
            while let Some(event) = monitor.try_event() {
                match event {
                    Ok(Some(_summary)) => refresh = true,
                    Ok(None) => {}
                    Err(error) => errors.push(error),
                }
            }
        }
        for error in errors {
            self.set_notice(&error, true);
        }
        if refresh {
            self.after_id = None;
            self.before_id = None;
            self.load_history();
        }
    }

    fn toggle_monitor(&mut self) {
        if self.monitor.is_some() {
            self.monitor = None;
            self.set_notice("Watching paused. Existing checkpoints are safe.", false);
            return;
        }
        let Some(vault) = self.vault.clone() else {
            return;
        };
        match Monitor::start(vault) {
            Ok(monitor) => {
                self.monitor = Some(monitor);
                self.set_notice(
                    "Watching is on. New changes will appear in the timeline.",
                    false,
                );
            }
            Err(error) => self.set_notice(&format!("Could not start watching: {error:#}"), true),
        }
    }

    fn choose_after(&mut self, id: String) {
        if self.after_id.as_deref() == Some(id.as_str()) {
            return;
        }
        self.after_id = Some(id.clone());
        let index = self
            .history
            .iter()
            .position(|item| item.id == id)
            .unwrap_or(0);
        self.before_id = self.history.get(index + 1).map(|item| item.id.clone());
        self.load_pair();
    }

    fn set_notice(&mut self, message: &str, is_error: bool) {
        self.notice = Some((message.to_owned(), is_error));
    }

    fn ask_prompt(&mut self, question: String) {
        let (Some(vault), Some(after)) = (self.vault.clone(), self.after_id.clone()) else {
            return;
        };
        let question = question.trim().to_owned();
        if question.is_empty() || self.assistant_pending {
            return;
        }
        let before = self.before_id.clone();
        let history = self.history.clone();
        let epoch = self.epoch;
        let tx = self.workers_tx.clone();
        self.assistant_question.clone_from(&question);
        self.assistant_pending = true;
        self.assistant_answer = None;
        self.assistant_input.clear();
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = ask(&vault, &history, before.as_deref(), &after, &question)
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::Assistant { epoch, result });
        });
    }

    fn read_answer(&mut self, answer: &Answer) {
        if self.speaking {
            return;
        }
        let epoch = self.epoch;
        let tx = self.workers_tx.clone();
        let spoken = format!("{}. {}", answer.heading, answer.detail);
        self.speaking = true;
        self.pending_workers += 1;
        thread::spawn(move || {
            let result = cockpit::speak(&spoken).map_err(|error| format!("{error:#}"));
            let _ = tx.send(WorkerEvent::Voice { epoch, result });
        });
    }

    fn review(&mut self, review: Review) {
        self.before_id = review.before;
        self.after_id = Some(review.after);
        self.change_filter = review.filter;
        self.query.clear();
        self.load_pair();
    }

    fn jarvis_panel(&mut self, ui: &mut egui::Ui) {
        let (art, _) = ui.allocate_exact_size(vec2(ui.available_width(), 104.0), Sense::hover());
        let painter = ui.painter();
        cockpit::field(painter, art, self.phase, 0.88);
        let orbital_center = egui::pos2(art.left() + art.width() * 0.78, art.center().y);
        cockpit::orbit(
            &painter.with_clip_rect(art),
            orbital_center,
            39.0,
            self.phase,
        );
        painter.rect_stroke(art, 7.0, Stroke::new(1.0, EDGE), StrokeKind::Inside);
        painter.text(
            art.left_top() + vec2(15.0, 19.0),
            egui::Align2::LEFT_TOP,
            "Jarvis",
            egui::FontId::proportional(29.0),
            PAPER,
        );
        painter.text(
            art.left_top() + vec2(16.0, 58.0),
            egui::Align2::LEFT_TOP,
            "Offline vault assistant",
            egui::FontId::proportional(12.0),
            TEAL,
        );
        ui.add_space(5.0);
        let can_ask = self.after_id.is_some() && !self.assistant_pending;
        let mut submitted = false;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 61.0).max(55.0);
            let response = ui.add_enabled(
                can_ask,
                egui::TextEdit::singleline(&mut self.assistant_input)
                    .char_limit(350)
                    .desired_width(width)
                    .hint_text("Ask about your files…"),
            );
            if self.assistant_focus && can_ask {
                response.request_focus();
                self.assistant_focus = false;
            }
            let enter = (response.lost_focus() || response.has_focus())
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            submitted = ui
                .add_enabled(can_ask, egui::Button::new(RichText::new("Ask").color(TEAL)))
                .clicked()
                || enter;
        });
        if submitted && can_ask {
            self.ask_prompt(self.assistant_input.clone());
        }
        if self.after_id.is_none() {
            ui.label(
                RichText::new("Open a vault with a saved checkpoint to ask Jarvis.").color(SOFT),
            );
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for (label, question) in [
                ("What changed?", "What changed?"),
                ("What was deleted?", "What was deleted?"),
                (
                    "Where should I rewind?",
                    "Which checkpoint should I restore?",
                ),
                ("Verify vault", "Verify vault"),
            ] {
                if ui
                    .add_enabled(
                        can_ask,
                        egui::Button::new(RichText::new(label).size(10.5)).small(),
                    )
                    .clicked()
                {
                    self.ask_prompt(question.into());
                }
            }
        });
        ui.add_space(7.0);
        if self.assistant_pending {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading saved checkpoints…");
            });
        }
        let Some(answer) = self.assistant_answer.clone() else {
            return;
        };
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                ui.colored_label(ROSE, error);
                return;
            }
        };
        egui::ScrollArea::vertical()
            .id_salt("jarvis_answer")
            .show(ui, |ui| {
                egui::Frame::new()
                    .fill(PANEL_HI)
                    .stroke(Stroke::new(1.0, EDGE))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(11))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(&self.assistant_question)
                                .size(11.0)
                                .color(VIOLET),
                        );
                        ui.label(RichText::new(&answer.heading).size(20.0).strong());
                        ui.label(RichText::new(&answer.detail).size(12.0).color(SOFT));
                        ui.horizontal_wrapped(|ui| {
                            if let Some(review) = &answer.action
                                && ui.button("Review comparison").clicked()
                            {
                                self.review(review.clone());
                            }
                            if ui
                                .add_enabled(
                                    !self.speaking,
                                    egui::Button::new(if self.speaking {
                                        "Reading…"
                                    } else {
                                        "Read aloud"
                                    }),
                                )
                                .clicked()
                            {
                                self.read_answer(&answer);
                            }
                        });
                    });
                for item in &answer.evidence {
                    ui.separator();
                    let selectable = item.checkpoint.is_some()
                        || answer.action.as_ref().is_some_and(|review| {
                            self.before_id == review.before
                                && self.after_id.as_deref() == Some(&review.after)
                        });
                    let response = ui.add(
                        egui::Label::new(
                            RichText::new(&item.label).size(11.5).color(if selectable {
                                PAPER
                            } else {
                                SOFT
                            }),
                        )
                        .wrap()
                        .sense(if selectable {
                            Sense::click()
                        } else {
                            Sense::hover()
                        }),
                    );
                    ui.label(RichText::new(&item.detail).size(10.0).color(SOFT));
                    if response.clicked() {
                        if let (Some(checkpoint), Some(latest)) =
                            (&item.checkpoint, self.history.first())
                        {
                            self.assistant_visible = false;
                            self.review(Review {
                                before: Some(checkpoint.clone()),
                                after: latest.id.clone(),
                                filter: None,
                            });
                        } else if let Some(index) = self
                            .changes
                            .iter()
                            .position(|change| change.path == item.label)
                        {
                            self.selected_change = Some(index);
                            self.assistant_visible = false;
                            self.request_preview();
                        }
                    }
                }
            });
    }

    fn header(&mut self, context: &egui::Context) {
        egui::TopBottomPanel::top("beforeline_header")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(18, 12)),
            )
            .show(context, |ui| {
                ui.horizontal(|ui| {
                    let (mark, _) = ui.allocate_exact_size(vec2(33.0, 33.0), Sense::hover());
                    let painter = ui.painter();
                    painter.rect_filled(mark, 9.0, PANEL_HI);
                    painter.rect_stroke(mark, 9.0, Stroke::new(1.0, VIOLET), StrokeKind::Inside);
                    cockpit::orbit(painter, mark.center(), 10.0, self.phase);
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Beforeline").size(22.0).strong());
                        ui.label(
                            RichText::new("LOCAL FILE HISTORY")
                                .size(9.5)
                                .monospace()
                                .color(SOFT),
                        );
                    });
                    ui.separator();
                    if self.vault.is_some() {
                        ui.label(RichText::new(&self.root_name).size(14.0).color(PAPER));
                        ui.label(RichText::new("watched folder").size(10.5).color(SOFT));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button(if self.motion {
                                "Motion on"
                            } else {
                                "Motion off"
                            })
                            .on_hover_text("Toggle animation in the starfield")
                            .clicked()
                        {
                            self.motion = !self.motion;
                        }
                        if ui.button("Open vault").clicked() {
                            self.start_open_dialog();
                        }
                        if ui.button("New vault").clicked() {
                            self.start_create_dialog();
                        }
                        if self.vault.is_some() {
                            let watching = self.monitor.is_some();
                            let (color, title) = if watching {
                                (TEAL, "WATCHING")
                            } else {
                                (SOFT, "PAUSED")
                            };
                            status_pill(ui, color, title);
                            if ui
                                .add_enabled(
                                    !self.switching,
                                    egui::Button::new(if watching {
                                        "Pause watch"
                                    } else {
                                        "Start watch"
                                    }),
                                )
                                .clicked()
                            {
                                self.toggle_monitor();
                            }
                            if ui
                                .add_enabled(
                                    self.busy_action.is_none(),
                                    egui::Button::new("Snapshot now"),
                                )
                                .clicked()
                            {
                                self.begin_checkpoint();
                            }
                        } else if self.switching {
                            ui.spinner();
                        }
                    });
                });
            });
    }

    fn timeline_panel(&mut self, context: &egui::Context) {
        egui::SidePanel::left("checkpoint_timeline")
            .resizable(true)
            .default_width(276.0)
            .width_range(235.0..=350.0)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(context, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("TIMELINE").monospace().size(11.0).color(SOFT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} saved", self.history.len()))
                                .size(10.5)
                                .color(SOFT),
                        );
                    });
                });
                ui.add_space(9.0);
                if let Some(action) = self.busy_action {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(action).color(SOFT).size(11.0));
                    });
                    ui.add_space(4.0);
                }
                if self.history.is_empty() {
                    if self.vault.is_some() && !self.switching {
                        ui.add_space(15.0);
                        ui.label(RichText::new("No checkpoints yet").size(15.0).strong());
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Save a starting point, then let Beforeline watch for changes.",
                            )
                            .size(11.5)
                            .color(SOFT),
                        );
                        ui.add_space(12.0);
                        if ui.button("Save first checkpoint").clicked() {
                            self.begin_checkpoint();
                        }
                    } else if self.switching {
                        ui.label(RichText::new("Getting the archive ready…").color(SOFT));
                    } else {
                        ui.label(RichText::new("Your checkpoints will appear here.").color(SOFT));
                    }
                } else {
                    let mut selected = None;
                    egui::ScrollArea::vertical()
                        .id_salt("timeline_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (index, item) in self.history.iter().enumerate() {
                                let is_selected =
                                    self.after_id.as_deref() == Some(item.id.as_str());
                                let accent = if is_selected { TEAL } else { EDGE };
                                ui.horizontal(|ui| {
                                    let (rail, _) =
                                        ui.allocate_exact_size(vec2(17.0, 59.0), Sense::hover());
                                    let center = rail.center();
                                    if index + 1 < self.history.len() {
                                        ui.painter().line_segment(
                                            [
                                                egui::pos2(center.x, rail.top()),
                                                egui::pos2(center.x, rail.bottom()),
                                            ],
                                            Stroke::new(1.0, EDGE),
                                        );
                                    }
                                    ui.painter().circle_filled(
                                        center,
                                        if is_selected { 5.0 } else { 3.5 },
                                        accent,
                                    );
                                    let card_width = (ui.available_width() - 20.0).max(0.0);
                                    let card = egui::Frame::new()
                                        .fill(if is_selected { PANEL_HI } else { PANEL })
                                        .stroke(Stroke::new(
                                            1.0,
                                            if is_selected {
                                                Color32::from_rgb(63, 110, 111)
                                            } else {
                                                PANEL
                                            },
                                        ))
                                        .corner_radius(7.0)
                                        .inner_margin(egui::Margin::symmetric(9, 7))
                                        .show(ui, |ui| {
                                            ui.vertical(|ui| {
                                                ui.set_width(card_width);
                                                ui.horizontal(|ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&item.label)
                                                                .size(12.0)
                                                                .strong(),
                                                        )
                                                        .truncate(),
                                                    );
                                                    if item.warnings > 0 {
                                                        ui.label(
                                                            RichText::new("! ")
                                                                .color(GOLD)
                                                                .strong()
                                                                .size(11.0),
                                                        );
                                                    }
                                                });
                                                ui.label(
                                                    RichText::new(format_time(item.captured_ms))
                                                        .size(10.5)
                                                        .color(SOFT),
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{} files  ·  {}",
                                                        item.files,
                                                        format_bytes(item.bytes)
                                                    ))
                                                    .size(10.0)
                                                    .color(SOFT),
                                                );
                                            })
                                        });
                                    let response = ui.interact(
                                        card.response.rect,
                                        ui.id().with(("timeline_item", index)),
                                        Sense::click(),
                                    );
                                    if response.clicked() {
                                        selected = Some(item.id.clone());
                                    }
                                    if response.hovered() {
                                        ui.painter().rect_stroke(
                                            card.response.rect,
                                            7.0,
                                            Stroke::new(1.0, Color32::from_rgb(68, 94, 117)),
                                            StrokeKind::Inside,
                                        );
                                    }
                                });
                                ui.add_space(2.0);
                            }
                        });
                    if let Some(id) = selected {
                        self.choose_after(id);
                    }
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Recovered files go into a fresh folder.")
                            .size(10.5)
                            .color(SOFT),
                    );
                });
            });
    }

    fn inspector_panel(&mut self, context: &egui::Context) {
        egui::SidePanel::right("change_inspector")
            .resizable(true)
            .default_width(340.0)
            .width_range(285.0..=440.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::same(14)))
            .show(context, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.assistant_visible, true, RichText::new("Jarvis").color(TEAL))
                        .on_hover_text("Command or Ctrl+K");
                    ui.selectable_value(&mut self.assistant_visible, false, "File inspector");
                });
                ui.separator();
                if self.assistant_visible {
                    self.jarvis_panel(ui);
                    return;
                }
                let Some(index) = self.selected_change else {
                    if self.history.is_empty() {
                        ui.label(RichText::new("A closer look will live here.").color(SOFT));
                    } else {
                        ui.label(RichText::new("Select a changed file to inspect its path, size, and text preview.").color(SOFT));
                    }
                    self.restore_controls(ui, None);
                    return;
                };
                let Some(change) = self.changes.get(index).cloned() else {
                    self.restore_controls(ui, None);
                    return;
                };
                let (tone, label) = change_tone(&change.kind);
                status_pill(ui, tone, label);
                ui.add_space(7.0);
                ui.add(egui::Label::new(RichText::new(&change.path).size(15.0).strong()).wrap());
                if let Some(source) = change.before_path.as_deref().filter(|path| *path != change.path) {
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("Moved from  {source}")).size(11.0).color(SOFT));
                }
                ui.add_space(10.0);
                self.file_metadata(ui, &change);
                ui.add_space(10.0);
                self.preview_panel(ui);
                ui.add_space(12.0);
                self.restore_controls(ui, Some(&change));
                self.snapshot_warnings(ui);
            });
    }

    fn file_metadata(&self, ui: &mut egui::Ui, change: &Change) {
        ui.label(
            RichText::new("FILE METADATA")
                .monospace()
                .size(9.5)
                .color(SOFT),
        );
        ui.add_space(5.0);
        egui::Grid::new("file_metadata_grid")
            .num_columns(3)
            .spacing([8.0, 5.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Side").size(10.0).color(SOFT));
                ui.label(RichText::new("Size").size(10.0).color(SOFT));
                ui.label(RichText::new("Content hash").size(10.0).color(SOFT));
                ui.end_row();
                for (name, record) in [
                    ("Before", change.before.as_ref()),
                    ("After", change.after.as_ref()),
                ] {
                    ui.label(RichText::new(name).size(10.5));
                    if let Some(record) = record {
                        ui.label(
                            RichText::new(format_bytes(record.bytes))
                                .size(10.5)
                                .monospace(),
                        );
                        ui.label(
                            RichText::new(short_hash(&record.hash))
                                .size(9.5)
                                .monospace()
                                .color(SOFT),
                        );
                    } else {
                        ui.label(RichText::new("—").color(SOFT));
                        ui.label(RichText::new("—").color(SOFT));
                    }
                    ui.end_row();
                }
            });
    }

    fn preview_panel(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("TEXT PREVIEW")
                    .monospace()
                    .size(9.5)
                    .color(SOFT),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new("UTF-8").monospace().size(9.0).color(SOFT));
            });
        });
        ui.add_space(5.0);
        egui::Frame::new()
            .fill(INK)
            .stroke(Stroke::new(1.0, EDGE))
            .corner_radius(7.0)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                if self.preview_loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("Reading bounded text preview…")
                                .size(10.5)
                                .color(SOFT),
                        );
                    });
                    return;
                }
                match self.content_preview.as_ref() {
                    Some(ContentPreview::Text(lines)) if lines.is_empty() => {
                        ui.label(
                            RichText::new("No text content difference in this file.")
                                .size(10.5)
                                .color(SOFT),
                        );
                    }
                    Some(ContentPreview::Text(lines)) => self.render_diff_lines(ui, lines),
                    Some(ContentPreview::Unavailable(reason)) => {
                        ui.label(RichText::new(reason).size(10.5).color(SOFT));
                    }
                    None => {
                        ui.label(
                            RichText::new("Choose a file from the comparison list.")
                                .size(10.5)
                                .color(SOFT),
                        );
                    }
                }
            });
    }

    fn render_diff_lines(&self, ui: &mut egui::Ui, lines: &[DiffLine]) {
        egui::ScrollArea::vertical()
            .id_salt("preview_lines")
            .max_height(230.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for line in lines.iter().take(220) {
                    let (color, background, marker, number) = match line.kind {
                        LineKind::Added => (TEAL, GREEN_BG, "+", line.after),
                        LineKind::Removed => (ROSE, RED_BG, "−", line.before),
                        LineKind::Equal => (SOFT, INK, " ", line.after.or(line.before)),
                    };
                    let number = number.map(|number| number.to_string()).unwrap_or_default();
                    egui::Frame::new()
                        .fill(background)
                        .inner_margin(egui::Margin::symmetric(4, 1))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [27.0, 14.0],
                                    egui::Label::new(
                                        RichText::new(number).monospace().size(9.0).color(SOFT),
                                    )
                                    .truncate(),
                                );
                                ui.add_sized(
                                    [11.0, 14.0],
                                    egui::Label::new(
                                        RichText::new(marker).monospace().size(10.0).color(color),
                                    ),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(preview_line_text(&line.text))
                                            .monospace()
                                            .size(9.6)
                                            .color(if line.kind == LineKind::Equal {
                                                PAPER
                                            } else {
                                                color
                                            }),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                }
                if lines.len() > 220 {
                    ui.label(
                        RichText::new(format!(
                            "Showing first 220 of {} preview lines.",
                            lines.len()
                        ))
                        .size(9.5)
                        .color(SOFT),
                    );
                }
            });
    }

    fn restore_controls(&mut self, ui: &mut egui::Ui, change: Option<&Change>) {
        ui.separator();
        ui.label(
            RichText::new("RECOVER A COPY")
                .monospace()
                .size(9.5)
                .color(SOFT),
        );
        let can_restore = self.before_snapshot.is_some() && self.busy_action.is_none();
        let selected_path = change.and_then(|change| self.recoverable_path(change));
        ui.add_space(4.0);
        if ui
            .add_enabled(
                can_restore,
                egui::Button::new("Restore before checkpoint…")
                    .min_size(vec2(ui.available_width(), 32.0)),
            )
            .clicked()
        {
            self.begin_restore(Vec::new());
        }
        if let Some(path) = selected_path {
            if ui
                .add_enabled(
                    can_restore,
                    egui::Button::new("Restore this old file…")
                        .min_size(vec2(ui.available_width(), 30.0)),
                )
                .clicked()
            {
                self.begin_restore(vec![path]);
            }
        } else {
            ui.add_enabled(
                false,
                egui::Button::new("Restore selected old file…")
                    .min_size(vec2(ui.available_width(), 30.0)),
            );
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Choose a parent folder. A fresh recovery folder will be created inside it.",
            )
            .size(10.0)
            .color(SOFT),
        );
    }

    fn recoverable_path(&self, change: &Change) -> Option<String> {
        let snapshot = self.before_snapshot.as_ref()?;
        let preferred = change.before_path.as_deref().unwrap_or(&change.path);
        if snapshot.files.contains_key(preferred) {
            Some(preferred.to_owned())
        } else {
            None
        }
    }

    fn snapshot_warnings(&self, ui: &mut egui::Ui) {
        let mut warnings = Vec::new();
        if let Some(snapshot) = &self.before_snapshot {
            warnings.extend(snapshot.warnings.iter().map(|text| ("Before", text)));
        }
        if let Some(snapshot) = &self.after_snapshot {
            warnings.extend(snapshot.warnings.iter().map(|text| ("After", text)));
        }
        if warnings.is_empty() {
            return;
        }
        ui.add_space(7.0);
        ui.label(
            RichText::new("CHECKPOINT WARNINGS")
                .monospace()
                .size(9.5)
                .color(GOLD),
        );
        for (side, warning) in warnings.into_iter().take(5) {
            ui.label(
                RichText::new(format!("{side} · {warning}"))
                    .size(10.0)
                    .color(GOLD),
            );
        }
    }

    fn main_panel(&mut self, context: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(INK)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(context, |ui| {
                cockpit::field(ui.painter(), ui.max_rect().expand(16.0), self.phase, 0.61);
                if self.vault.is_none() {
                    self.empty_state(ui);
                    return;
                }
                if let Some((message, is_error)) = self.notice.clone() {
                    let color = if is_error { ROSE } else { TEAL };
                    egui::Frame::new()
                        .fill(if is_error {
                            RED_BG
                        } else {
                            Color32::from_rgb(23, 52, 49)
                        })
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(if is_error { "!" } else { "✓" })
                                        .color(color)
                                        .strong(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(message).size(11.0).color(if is_error {
                                            PAPER
                                        } else {
                                            TEAL
                                        }),
                                    )
                                    .wrap(),
                                );
                                if ui.small_button("×").clicked() {
                                    self.notice = None;
                                }
                            });
                        });
                    ui.add_space(8.0);
                }
                self.vault_overview(ui);
                ui.add_space(12.0);
                self.comparison_controls(ui);
                ui.add_space(10.0);
                self.summary_strip(ui);
                self.warning_report(ui);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("FILES").monospace().size(10.0).color(SOFT));
                    egui::ComboBox::from_id_salt("change_kind_filter")
                        .selected_text(
                            self.change_filter
                                .map(change_kind_label)
                                .unwrap_or("All changes"),
                        )
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.change_filter, None, "All changes");
                            for kind in [
                                ChangeKind::Added,
                                ChangeKind::Removed,
                                ChangeKind::Modified,
                                ChangeKind::Moved,
                            ] {
                                ui.selectable_value(
                                    &mut self.change_filter,
                                    Some(kind),
                                    change_kind_label(kind),
                                );
                            }
                        });
                    ui.add_sized(
                        [ui.available_width().min(240.0), 25.0],
                        egui::TextEdit::singleline(&mut self.query).hint_text("Search paths…"),
                    );
                });
                ui.add_space(6.0);
                self.change_list(ui);
            });
    }

    fn vault_overview(&mut self, ui: &mut egui::Ui) {
        let (hero, _) = ui.allocate_exact_size(vec2(ui.available_width(), 153.0), Sense::hover());
        let painter = ui.painter();
        cockpit::field(painter, hero, self.phase, 1.15);
        let center = egui::pos2(hero.left() + hero.width() * 0.77, hero.center().y);
        let orbital_radius = (hero.width() * 0.105).clamp(33.0, 70.0);
        cockpit::orbit(
            &painter.with_clip_rect(hero),
            center,
            orbital_radius,
            self.phase,
        );
        painter.rect_stroke(hero, 9.0, Stroke::new(1.0, EDGE), StrokeKind::Inside);
        let content = egui::Rect::from_min_size(
            hero.min + vec2(22.0, 19.0),
            vec2((hero.width() * 0.59 - 22.0).max(110.0), 118.0),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(content)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let ui = &mut child;
        ui.label(
            RichText::new("FILE HISTORY")
                .size(10.0)
                .monospace()
                .color(VIOLET),
        );
        ui.add(egui::Label::new(RichText::new(&self.root_name).size(29.0).strong()).truncate());
        let count = self.history.len();
        ui.label(
            RichText::new(format!(
                "{count} saved checkpoint{}",
                if count == 1 { "" } else { "s" }
            ))
            .size(12.0)
            .color(SOFT),
        );
        if ui
            .add_enabled(
                self.after_id.is_some(),
                egui::Button::new(RichText::new("Ask Jarvis").color(TEAL))
                    .fill(Color32::from_rgb(32, 39, 58)),
            )
            .clicked()
        {
            self.assistant_visible = true;
            self.assistant_focus = true;
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.13).max(28.0));
            let (art, _) = ui.allocate_exact_size(
                vec2(270.0_f32.min(ui.available_width()), 174.0),
                Sense::hover(),
            );
            let painter = ui.painter();
            cockpit::field(painter, art, self.phase, 1.2);
            cockpit::orbit(&painter.with_clip_rect(art), art.center(), 67.0, self.phase);
            painter.rect_stroke(art, 12.0, Stroke::new(1.0, EDGE), StrokeKind::Inside);
            ui.add_space(18.0);
            ui.label(RichText::new("Rewind your files.").size(34.0).strong());
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Save versions, see what changed, and recover a copy into a fresh folder.",
                )
                .size(14.0)
                .color(SOFT),
            );
            ui.add_space(20.0);
            ui.horizontal(|ui| {
                if ui.button("Create a vault").clicked() {
                    self.start_create_dialog();
                }
                if ui.button("Open a vault").clicked() {
                    self.start_open_dialog();
                }
                if ui
                    .add(egui::Button::new(RichText::new("Try the demo").color(TEAL)))
                    .clicked()
                {
                    self.start_demo();
                }
            });
            if self.switching {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(self.busy_action.unwrap_or("Working…")).color(SOFT));
                });
            }
            if let Some((message, is_error)) = &self.notice {
                ui.add_space(12.0);
                ui.label(RichText::new(message).color(if *is_error { ROSE } else { TEAL }));
            }
        });
    }

    fn comparison_controls(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(PANEL)
            .stroke(Stroke::new(1.0, EDGE))
            .corner_radius(9.0)
            .inner_margin(egui::Margin::symmetric(12, 9))
            .show(ui, |ui| {
                let mut new_before = self.before_id.clone();
                let mut new_after = self.after_id.clone();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("COMPARE").monospace().size(10.0).color(SOFT));
                    ui.add_space(5.0);
                    egui::ComboBox::from_id_salt("before_select")
                        .width((ui.available_width() * 0.37).clamp(130.0, 245.0))
                        .selected_text(
                            self.snapshot_label(self.before_id.as_deref())
                                .unwrap_or("Empty state"),
                        )
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut new_before, None, "Empty state");
                            for item in &self.history {
                                ui.selectable_value(
                                    &mut new_before,
                                    Some(item.id.clone()),
                                    &item.label,
                                );
                            }
                        });
                    ui.label(RichText::new("to").size(12.0).color(TEAL));
                    egui::ComboBox::from_id_salt("after_select")
                        .width((ui.available_width() * 0.37).clamp(130.0, 245.0))
                        .selected_text(
                            self.snapshot_label(self.after_id.as_deref())
                                .unwrap_or("Choose checkpoint"),
                        )
                        .show_ui(ui, |ui| {
                            for item in &self.history {
                                ui.selectable_value(
                                    &mut new_after,
                                    Some(item.id.clone()),
                                    &item.label,
                                );
                            }
                        });
                    let before_date = self
                        .summary(self.before_id.as_deref())
                        .map(|item| format_time(item.captured_ms))
                        .unwrap_or_else(|| "Start of history".to_owned());
                    let after_date = self
                        .summary(self.after_id.as_deref())
                        .map(|item| format_time(item.captured_ms))
                        .unwrap_or_default();
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("{before_date} to {after_date}"))
                            .size(10.0)
                            .color(SOFT),
                    );
                });
                if new_before != self.before_id || new_after != self.after_id {
                    self.before_id = new_before;
                    self.after_id = new_after;
                    self.load_pair();
                }
            });
    }

    fn summary_strip(&self, ui: &mut egui::Ui) {
        let (added, removed, modified, moved) = self.change_counts();
        ui.horizontal(|ui| {
            metric_card(ui, "ADDED", added, TEAL);
            metric_card(ui, "REMOVED", removed, ROSE);
            metric_card(ui, "MODIFIED", modified, GOLD);
            metric_card(ui, "MOVED", moved, BLUE);
            let warnings = self
                .before_snapshot
                .iter()
                .chain(self.after_snapshot.iter())
                .map(|snapshot| snapshot.warnings.len())
                .sum::<usize>();
            if warnings > 0 {
                egui::Frame::new()
                    .fill(Color32::from_rgb(54, 48, 34))
                    .corner_radius(7.0)
                    .inner_margin(egui::Margin::symmetric(9, 6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "⚠ {warnings} scan warning{}",
                                if warnings == 1 { "" } else { "s" }
                            ))
                            .size(10.5)
                            .color(GOLD),
                        );
                    });
            }
        });
    }

    fn warning_report(&self, ui: &mut egui::Ui) {
        let mut warnings = Vec::new();
        if let Some(snapshot) = &self.before_snapshot {
            warnings.extend(snapshot.warnings.iter().map(|warning| ("Before", warning)));
        }
        if let Some(snapshot) = &self.after_snapshot {
            warnings.extend(snapshot.warnings.iter().map(|warning| ("After", warning)));
        }
        if warnings.is_empty() {
            return;
        }
        egui::CollapsingHeader::new(
            RichText::new(format!("Checkpoint scan warnings ({})", warnings.len()))
                .size(10.5)
                .color(GOLD),
        )
        .id_salt("checkpoint_scan_warnings")
        .show(ui, |ui| {
            for (side, warning) in warnings.iter().take(8) {
                ui.label(
                    RichText::new(format!("{side} · {warning}"))
                        .size(10.0)
                        .color(GOLD),
                );
            }
            if warnings.len() > 8 {
                ui.label(
                    RichText::new(format!("{} additional warnings", warnings.len() - 8))
                        .size(9.5)
                        .color(SOFT),
                );
            }
        });
    }

    fn change_counts(&self) -> (usize, usize, usize, usize) {
        let mut counts = (0, 0, 0, 0);
        for change in &self.changes {
            match change.kind {
                ChangeKind::Added => counts.0 += 1,
                ChangeKind::Removed => counts.1 += 1,
                ChangeKind::Modified => counts.2 += 1,
                ChangeKind::Moved => counts.3 += 1,
            }
        }
        counts
    }

    fn change_list(&mut self, ui: &mut egui::Ui) {
        let key = (self.query.trim().to_lowercase(), self.change_filter);
        if self.row_filter.as_ref() != Some(&key) {
            let (query, kind) = &key;
            self.visible_changes = self
                .changes
                .iter()
                .enumerate()
                .filter_map(|(index, change)| {
                    let matches = kind.is_none_or(|kind| kind == change.kind)
                        && (query.is_empty()
                            || change.path.to_lowercase().contains(query)
                            || change
                                .before_path
                                .as_ref()
                                .is_some_and(|path| path.to_lowercase().contains(query)));
                    matches.then_some(index)
                })
                .collect();
            self.row_filter = Some(key);
        }
        egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(18, 16, 35, 174))
            .stroke(Stroke::new(1.0, EDGE))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(7, 6))
            .show(ui, |ui| {
                ui.set_min_height(ui.available_height());
                if self.visible_changes.is_empty() {
                    ui.add_space(12.0);
                    let message = if self.busy_action == Some("Opening checkpoints") {
                        "Loading the comparison…"
                    } else if self.after_snapshot.is_none() {
                        "Choose two checkpoints to see what changed."
                    } else if self.changes.is_empty() {
                        "No file changes between these checkpoints."
                    } else {
                        "No file paths match this filter."
                    };
                    ui.label(RichText::new(message).size(12.0).color(SOFT));
                    return;
                }
                let mut selected = None;
                let row_height = 37.0;
                egui::ScrollArea::vertical()
                    .id_salt("change_rows")
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, self.visible_changes.len(), |ui, range| {
                        for row in range {
                            let index = self.visible_changes[row];
                            let change = &self.changes[index];
                            let (color, label) = change_tone(&change.kind);
                            let active = self.selected_change == Some(index);
                            let (rect, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), row_height),
                                Sense::hover(),
                            );
                            let response = ui.interact(
                                rect,
                                ui.id().with(("change_row", index)),
                                Sense::click(),
                            );
                            response.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::SelectableLabel,
                                    true,
                                    active,
                                    &change.path,
                                )
                            });
                            let background = if active {
                                Color32::from_rgb(54, 43, 85)
                            } else if response.hovered() {
                                PANEL_HI
                            } else {
                                Color32::from_rgba_unmultiplied(
                                    25,
                                    21,
                                    45,
                                    if row % 2 == 0 { 155 } else { 93 },
                                )
                            };
                            let painter = ui.painter();
                            painter.rect_filled(rect, 5.0, background);
                            if active || response.has_focus() {
                                painter.rect_stroke(
                                    rect,
                                    5.0,
                                    Stroke::new(1.0, VIOLET),
                                    StrokeKind::Inside,
                                );
                            }
                            let baseline = egui::pos2(rect.left() + 12.0, rect.center().y);
                            painter.text(
                                baseline,
                                egui::Align2::LEFT_CENTER,
                                label.to_uppercase(),
                                egui::FontId::monospace(9.5),
                                color,
                            );
                            let name_left = rect.left() + 91.0;
                            let name_right = (rect.right() - 76.0).max(name_left + 1.0);
                            let clip = egui::Rect::from_min_max(
                                egui::pos2(name_left, rect.top()),
                                egui::pos2(name_right, rect.bottom()),
                            );
                            let name_painter = painter.with_clip_rect(clip);
                            if let Some(old_path) = &change.before_path {
                                name_painter.text(
                                    egui::pos2(name_left, rect.top() + 4.0),
                                    egui::Align2::LEFT_TOP,
                                    &change.path,
                                    egui::FontId::proportional(12.0),
                                    PAPER,
                                );
                                name_painter.text(
                                    egui::pos2(name_left, rect.top() + 20.0),
                                    egui::Align2::LEFT_TOP,
                                    format!("from {old_path}"),
                                    egui::FontId::proportional(10.5),
                                    SOFT,
                                );
                            } else {
                                name_painter.text(
                                    egui::pos2(name_left, rect.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    &change.path,
                                    egui::FontId::proportional(12.0),
                                    PAPER,
                                );
                            }
                            if let Some(record) = change.after.as_ref().or(change.before.as_ref()) {
                                painter.text(
                                    egui::pos2(rect.right() - 10.0, rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    format_bytes(record.bytes),
                                    egui::FontId::monospace(9.5),
                                    SOFT,
                                );
                            }
                            if response.clicked() {
                                selected = Some(index);
                            }
                            if response.hovered() {
                                response.on_hover_text(&change.path);
                            }
                        }
                    });
                if let Some(index) = selected {
                    self.selected_change = Some(index);
                    self.assistant_visible = false;
                    self.request_preview();
                }
            });
    }

    fn snapshot_label(&self, id: Option<&str>) -> Option<&str> {
        let id = id?;
        self.history
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.label.as_str())
    }

    fn summary(&self, id: Option<&str>) -> Option<&SnapshotSummary> {
        let id = id?;
        self.history.iter().find(|item| item.id == id)
    }

    fn receive_capture(&mut self, context: &egui::Context) {
        let Some(path) = self.capture.as_ref() else {
            return;
        };
        self.capture_frames = self.capture_frames.saturating_add(1);
        if self.capture_frames > 400 {
            self.finish_capture(
                Err("Timed out waiting for the native window to settle.".to_owned()),
                context,
            );
            return;
        }
        if !self.capture_requested {
            if self.pending_workers == 0 {
                self.capture_stable_frames = self.capture_stable_frames.saturating_add(1);
            } else {
                self.capture_stable_frames = 0;
            }
            if self.capture_stable_frames >= 8 {
                self.capture_requested = true;
                context.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                    egui::UserData::default(),
                ));
            }
            context.request_repaint_after(Duration::from_millis(25));
            return;
        }
        let screenshot = context.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(screenshot) = screenshot {
            let bytes = screenshot
                .pixels
                .iter()
                .flat_map(|pixel| pixel.to_array())
                .collect::<Vec<_>>();
            let saved = image::save_buffer_with_format(
                path,
                &bytes,
                screenshot.size[0] as u32,
                screenshot.size[1] as u32,
                image::ColorType::Rgba8,
                image::ImageFormat::Png,
            )
            .map_err(|error| format!("Could not save the screenshot: {error}"));
            self.finish_capture(saved, context);
        } else {
            context.request_repaint_after(Duration::from_millis(25));
        }
    }

    fn finish_capture(&mut self, result: std::result::Result<(), String>, context: &egui::Context) {
        self.capture = None;
        if let Some(outcome) = self.capture_outcome.take() {
            let _ = outcome.set(result);
            context.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for BeforelineApp {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_worker_events();
        self.poll_monitor();
        if context.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
            self.assistant_visible = true;
            self.assistant_focus = true;
        }
        if self.motion && self.capture.is_none() && context.input(|input| input.focused) {
            self.phase = context.input(|input| input.time) as f32;
            context.request_repaint_after(Duration::from_millis(45));
        }
        self.header(context);
        self.timeline_panel(context);
        self.inspector_panel(context);
        self.main_panel(context);
        self.receive_capture(context);
        if self.capture.is_some() || self.pending_workers > 0 {
            context.request_repaint_after(Duration::from_millis(25));
        } else if self.monitor.is_some() {
            context.request_repaint_after(Duration::from_millis(250));
        }
    }
}

fn preview_line_text(line: &str) -> std::borrow::Cow<'_, str> {
    if let Some(text) = line.strip_suffix("␍␊") {
        format!("{text} [CRLF]").into()
    } else if let Some(text) = line.strip_suffix('␍') {
        format!("{text} [CR]").into()
    } else if let Some(text) = line.strip_suffix('␊') {
        text.into()
    } else {
        format!("{line} [no newline]").into()
    }
}

fn style() -> egui::Style {
    let mut style = egui::Style::default();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = INK;
    style.visuals.window_fill = PANEL;
    style.visuals.extreme_bg_color = INK;
    style.visuals.faint_bg_color = PANEL;
    style.visuals.override_text_color = Some(PAPER);
    style.visuals.selection.bg_fill = Color32::from_rgb(54, 43, 85);
    style.visuals.selection.stroke = Stroke::new(1.0, TEAL);
    style.visuals.widgets.noninteractive.bg_fill = PANEL;
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, EDGE);
    style.visuals.widgets.inactive.weak_bg_fill = PANEL_HI;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, EDGE);
    style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(49, 40, 78);
    style.visuals.widgets.active.weak_bg_fill = Color32::from_rgb(64, 48, 101);
    style.spacing.item_spacing = vec2(8.0, 7.0);
    style.spacing.button_padding = vec2(12.0, 6.0);
    style
}

fn status_pill(ui: &mut egui::Ui, color: Color32, label: &str) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            28,
        ))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 90),
        ))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(
                RichText::new(label)
                    .monospace()
                    .size(9.5)
                    .color(color)
                    .strong(),
            );
        });
}

fn metric_card(ui: &mut egui::Ui, label: &str, value: usize, color: Color32) {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, EDGE))
        .corner_radius(7.0)
        .inner_margin(egui::Margin::symmetric(9, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{value}"))
                        .size(16.0)
                        .strong()
                        .color(color),
                );
                ui.vertical(|ui| {
                    ui.label(RichText::new(label).monospace().size(8.5).color(SOFT));
                    ui.label(
                        RichText::new(if value == 1 { "file" } else { "files" })
                            .size(9.0)
                            .color(SOFT),
                    );
                });
            });
        });
}

fn change_tone(kind: &ChangeKind) -> (Color32, &'static str) {
    match kind {
        ChangeKind::Added => (TEAL, "Added"),
        ChangeKind::Removed => (ROSE, "Removed"),
        ChangeKind::Modified => (GOLD, "Modified"),
        ChangeKind::Moved => (BLUE, "Moved"),
    }
}

fn change_kind_label(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "Added",
        ChangeKind::Removed => "Removed",
        ChangeKind::Modified => "Modified",
        ChangeKind::Moved => "Moved",
    }
}

fn empty_snapshot() -> Snapshot {
    Snapshot {
        id: "empty".to_owned(),
        captured_ms: 0,
        label: "Empty state".to_owned(),
        files: BTreeMap::new(),
        directories: BTreeSet::new(),
        warnings: Vec::new(),
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .or_else(|| path.file_stem())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Selected folder".to_owned())
}

fn format_time(milliseconds: u64) -> String {
    use chrono::{Local, TimeZone, Utc};
    let Ok(ms) = i64::try_from(milliseconds) else {
        return "Unknown time".to_owned();
    };
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|time| {
            time.with_timezone(&Local)
                .format("%b %e · %I:%M %p")
                .to_string()
                .trim()
                .to_owned()
        })
        .unwrap_or_else(|| "Unknown time".to_owned())
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(12).collect()
}

fn paths_overlap(root: &Path, vault: &Path) -> bool {
    let root = normalize_path(root);
    let vault = normalize_path(vault);
    root == vault || root.starts_with(&vault) || vault.starts_with(&root)
}

fn normalize_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}
