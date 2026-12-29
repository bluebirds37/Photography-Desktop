use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::unbounded;
use gpui::prelude::*;
use gpui::*;
use smol::channel::{self, Receiver, Sender};

use crate::core::agent::{self, Task as AgentTask};
use crate::core::analysis::{import_folder, visual_curve_from_thumbs};
use crate::core::deflicker::{compute_deflicker, flicker_score, DeflickerOptions};
use crate::core::ffmpeg::{self, FfmpegStatus, InstallEvent, ManagedVersion};
use crate::core::holy_grail::{apply_hg, apply_to_images, inputs, optimize_hg, HGOptions};
use crate::core::model::{
    AdjustColumn, Adjustments, DeflickerAccuracy, EncoderPreset, ImageEntry, OutputCodec,
    OutputFormat, RateControl, RenderSettings, Sequence, TransitionMode,
};
use crate::core::render::{default_output, render_sequence, RenderEvent};
use crate::core::transition::interpolate_adjustments;
use crate::core::xmp;

const CANVAS_DEEP: u32 = 0x07080a;
const CANVAS: u32 = 0x0a0c0f;
const PANEL: u32 = 0x101318;
const SURFACE: u32 = 0x161a20;
const CONTROL: u32 = 0x20252d;
const CONTROL_HOVER: u32 = 0x282e37;
const TRACK: u32 = 0x262c34;

// Lines.
const BORDER: u32 = 0x232830;
const BORDER_STRONG: u32 = 0x333a45;

// Text hierarchy, all >= 4.5:1 on PANEL.
const TEXT: u32 = 0xe9ecf1;
const TEXT_SECONDARY: u32 = 0xaab3bf;
const TEXT_MUTED: u32 = 0x808a97;
const TEXT_FAINT: u32 = 0x6f7985;

// Accent and semantics.
const ACCENT: u32 = 0x5b9dff;
const ACCENT_HOVER: u32 = 0x7db4ff;
const ACCENT_SOFT: u32 = 0x162539;
const ACCENT_LINE: u32 = 0x2c4c78;
const SELECTION: u32 = 0x1b2d45;
const ON_ACCENT: u32 = 0x07101a;
const WARNING: u32 = 0xe6b45f;
const WARNING_SOFT: u32 = 0x2a2114;
const SUCCESS: u32 = 0x5bd39a;
const DANGER: u32 = 0xef7070;
const DANGER_SOFT: u32 = 0x2e1719;

macro_rules! children {
    ($($x:expr),* $(,)?) => {
        vec![$($x.into_any_element()),*]
    };
}

mod images;
mod overlay;
mod search;
mod settings;
mod shortcuts;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Adjust,
    Tools,
    Render,
}

enum Msg {
    ApiTest(u64, Result<String, String>),
    Preset(usize, Result<crate::core::model::Adjustments, String>),
    Agent(agent::Event),
    AgentDone(Result<(), String>),
    PickFolder,
    Wake,
    Folder(Option<PathBuf>),
    Imported(Result<Sequence, String>),
    Preview(u64, Result<Arc<RenderImage>, String>),
    Thumbs(u64, images::Thumbnails),
    Progress {
        done: usize,
        total: usize,
        label: String,
    },
    Render(RenderEvent),
    RenderFailed(String),
    OutputPath(PathBuf),
    DeflickerDone {
        seq: Box<Sequence>,
        before: f32,
        after: f32,
    },
    Ffmpeg(InstallEvent),
}

pub struct TimelapseApp {
    agent_window: overlay::AgentWindow,
    settings: Option<settings::Dialog>,
    shortcuts: shortcuts::Shortcuts,
    workspace_focus: FocusHandle,
    search_focus: FocusHandle,
    image_search: String,
    search_selection: std::ops::Range<usize>,
    search_marked: Option<std::ops::Range<usize>>,
    settings_test: u64,
    panel_scroll: [ScrollHandle; 3],
    prompt: String,
    prompt_focus: FocusHandle,
    agent_running: bool,
    before_agent: Option<Sequence>,
    agent_status: String,
    color_band: usize,
    original_view: bool,
    copied_adjustments: Option<Adjustments>,
    preview_jobs: Sender<images::PreviewJob>,
    seq: Option<Sequence>,
    selected: usize,
    start_frame: Option<usize>,
    preview: Option<Arc<RenderImage>>,
    thumbs: images::ThumbCache,
    curves: Option<Arc<crate::ui::graph::Curves>>,
    project_generation: u64,
    preview_generation: u64,
    playing: bool,
    last_play: Instant,
    tab: Tab,
    status: String,
    toast: Option<(String, Instant)>,
    busy: bool,
    progress: Option<(usize, usize, String)>,
    render_running: bool,
    cancel: Option<Arc<AtomicBool>>,
    tx: Sender<Msg>,
    dirty: bool,
    last_save: Instant,
    auto_keyframe: bool,
    key_count: String,
    key_count_focus: FocusHandle,
    key_count_selected: bool,
    previous_keys: Option<(Vec<bool>, bool)>,
    deflicker_result: Option<(f32, f32)>,
    last_render: Option<PathBuf>,
    advanced_export: bool,
    ffmpeg_status: FfmpegStatus,
    ffmpeg_versions: Vec<ManagedVersion>,
    ffmpeg_install: Option<(String, f32)>,
    ffmpeg_busy: bool,
}

impl TimelapseApp {
    fn error_toast(&mut self, action: &str, error: &str) {
        let message = format!("{action}失败: {error}");
        if !matches!(error, "已取消" | "cancelled") {
            log::error!("{message}");
        }
        self.toast = Some((message, Instant::now()));
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let (tx, rx) = channel::bounded(64);
        let (preview_jobs, previews) = channel::bounded(1);
        let preview_tx = tx.clone();
        std::thread::spawn(move || images::preview_worker(previews, preview_tx));
        let mut app = Self {
            agent_window: Default::default(),
            settings: None,
            shortcuts: shortcuts::Shortcuts::load().unwrap_or_else(|error| {
                log::error!("读取快捷键设置失败: {error:#}");
                Default::default()
            }),
            workspace_focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            image_search: String::new(),
            search_selection: 0..0,
            search_marked: None,
            settings_test: 0,
            panel_scroll: Default::default(),
            preview_jobs,
            original_view: false,
            copied_adjustments: None,
            prompt: "自然调色，保留高光细节，避免过度饱和".into(),
            prompt_focus: cx.focus_handle(),
            agent_running: false,
            before_agent: None,
            agent_status: String::new(),
            color_band: 5,
            seq: None,
            selected: 0,
            start_frame: None,
            preview: None,
            thumbs: Default::default(),
            curves: None,
            project_generation: 0,
            preview_generation: 0,
            playing: false,
            last_play: Instant::now(),
            tab: Tab::Adjust,
            status: "打开一个图像文件夹，开始延时摄影后期".into(),
            toast: None,
            busy: false,
            progress: None,
            render_running: false,
            cancel: None,
            tx: tx.clone(),
            dirty: false,
            last_save: Instant::now(),
            auto_keyframe: true,
            key_count: "5".into(),
            key_count_focus: cx.focus_handle(),
            key_count_selected: false,
            previous_keys: None,
            deflicker_result: None,
            last_render: None,
            advanced_export: true,
            ffmpeg_status: ffmpeg::status(),
            ffmpeg_versions: ffmpeg::managed_versions(),
            ffmpeg_install: None,
            ffmpeg_busy: false,
        };
        app.start_loop(cx, rx);
        if ffmpeg::should_auto_install() {
            app.spawn_install(|tx| ffmpeg::auto_install(tx), cx);
        }
        let args: Vec<String> = std::env::args().skip(1).collect();
        for (i, arg) in args.iter().enumerate() {
            match arg.as_str() {
                "--tab" => {
                    app.tab = match args.get(i + 1).map(|s| s.as_str()) {
                        Some("tools") => Tab::Tools,
                        Some("agent") => {
                            app.agent_window.expanded = true;
                            Tab::Adjust
                        }
                        Some("render") => Tab::Render,
                        Some("settings") => {
                            app.settings = Some(settings::Dialog::new(
                                settings::Page::Api,
                                app.shortcuts.clone(),
                                cx,
                            ));
                            Tab::Adjust
                        }
                        _ => Tab::Adjust,
                    };
                }
                "--frame" => {
                    if let Some(n) = args.get(i + 1).and_then(|s| s.parse::<usize>().ok()) {
                        app.start_frame = Some(n.saturating_sub(1));
                    }
                }
                other if !other.starts_with("--") => {
                    let path = PathBuf::from(other);
                    if path.is_dir() {
                        app.import(path, cx);
                    }
                }
                _ => {}
            }
        }
        app
    }

    fn start_loop(&mut self, cx: &mut Context<Self>, rx: Receiver<Msg>) {
        cx.spawn(async move |this, cx| {
            let mut delay = Duration::from_millis(200);
            loop {
                let message = smol::future::race(async { Some(rx.recv().await) }, async {
                    Timer::after(delay).await;
                    None
                })
                .await;
                if matches!(message, Some(Err(_))) {
                    break;
                }
                let Ok(next_delay) = this.update(cx, |this, cx| {
                    let mut changed = false;
                    if let Some(Ok(msg)) = message {
                        this.handle(msg, cx);
                        for msg in std::iter::from_fn(|| rx.try_recv().ok()).take(63) {
                            this.handle(msg, cx);
                        }
                        changed = true;
                    }
                    let (tick_changed, next_delay) = this.tick();
                    if changed || tick_changed {
                        cx.notify();
                    }
                    next_delay
                }) else {
                    break;
                };
                delay = next_delay;
            }
        })
        .detach();
    }

    fn tick(&mut self) -> (bool, Duration) {
        let mut changed = false;
        let mut delay = Duration::from_millis(200);
        if let Some((_, at)) = &self.toast {
            let remaining = Duration::from_secs(4).saturating_sub(at.elapsed());
            if remaining.is_zero() {
                self.toast = None;
                changed = true;
            } else if remaining <= Duration::from_millis(200) {
                changed = true;
            }
        }
        if self.playing {
            let fps = self
                .seq
                .as_ref()
                .map(|s| s.render.fps)
                .unwrap_or(25.0)
                .max(1.0);
            let interval = Duration::from_secs_f32(1.0 / fps);
            let elapsed = self.last_play.elapsed();
            if elapsed >= interval {
                self.last_play = Instant::now() - (elapsed - interval).min(interval);
                changed = true;
                if let Some(seq) = &self.seq {
                    if !seq.images.is_empty() {
                        self.selected = (self.selected + 1) % seq.images.len();
                    }
                }
            }
            delay = interval
                .saturating_sub(self.last_play.elapsed())
                .max(Duration::from_millis(1));
        }
        if self.dirty && self.last_save.elapsed() > Duration::from_secs(2) && !self.busy {
            self.save_now();
            changed = true;
        }
        (changed, delay)
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::ApiTest(id, result) => {
                if id == self.settings_test {
                    if let Some(dialog) = self.settings.as_mut().filter(|dialog| dialog.testing) {
                        dialog.testing = false;
                        if let Err(error) = &result {
                            log::error!("API 连接测试失败: {error}");
                        }
                        dialog.message = Some(result);
                    }
                }
            }
            Msg::Preset(index, result) => {
                self.busy = false;
                match result {
                    Ok(adj) => {
                        if let Some(im) = self.seq.as_mut().and_then(|s| s.images.get_mut(index)) {
                            im.adj = adj;
                            im.keyframe |= self.auto_keyframe;
                            self.mark_dirty();
                            self.original_view = false;
                            self.request_preview(cx);
                            self.status = "已应用 XMP 调色参数".into();
                        }
                    }
                    Err(error) => {
                        if error != "已取消" {
                            log::error!("应用 XMP 失败: {error}");
                        }
                        self.toast = Some((error, Instant::now()));
                    }
                }
            }
            Msg::Agent(event) => match event {
                agent::Event::Stage(stage) => {
                    self.agent_status = stage.clone();
                    self.status = stage;
                    self.progress = None;
                }
                agent::Event::Graded(seq) => {
                    self.before_agent = self.seq.replace(*seq);
                    self.mark_dirty();
                    self.agent_status = "调色已应用，可在调整页修改".into();
                    self.request_preview(cx);
                }
                agent::Event::Render(RenderEvent::Finished { .. }) => {}
                agent::Event::Render(event) => self.handle(Msg::Render(event), cx),
                agent::Event::Finished(path) => {
                    self.agent_status = format!("已导出 {}", path.display());
                    self.last_render = Some(path);
                }
            },
            Msg::AgentDone(result) => {
                self.agent_running = false;
                self.busy = false;
                self.progress = None;
                self.cancel = None;
                if let Err(error) = result {
                    if !matches!(error.as_str(), "已取消" | "cancelled") {
                        log::error!("智能体任务失败: {error}");
                    }
                    self.agent_status = error;
                }
                self.status = self.agent_status.clone();
                if self.dirty {
                    self.save_now();
                }
            }
            Msg::Wake => {}
            Msg::PickFolder => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let picked = rfd::FileDialog::new()
                        .set_title("选择延时摄影序列文件夹")
                        .pick_folder();
                    let _ = tx.send_blocking(Msg::Folder(picked));
                });
            }
            Msg::Folder(Some(folder)) => self.import(folder, cx),
            Msg::Folder(None) => {}
            Msg::Imported(Ok(mut seq)) => {
                if self.seq.as_ref().is_none_or(|old| old.folder != seq.folder) {
                    self.image_search.clear();
                    self.search_marked = None;
                    self.search_selection = 0..0;
                }
                self.previous_keys = None;
                self.key_count = seq.images.len().min(5).to_string();
                self.before_agent = None;
                self.agent_status.clear();
                self.last_render = None;
                self.busy = false;
                self.progress = None;
                self.deflicker_result = None;
                if seq.sort_by_time {
                    seq.sort_images();
                }
                self.status = format!("已载入 {} 张图像", seq.images.len());
                let n = seq.images.len();
                let unchanged = self
                    .seq
                    .as_ref()
                    .is_some_and(|old| old.folder == seq.folder && old.images == seq.images);
                let selected = self
                    .start_frame
                    .take()
                    .unwrap_or(if unchanged { self.selected } else { 0 })
                    .min(n.saturating_sub(1));
                let reuse_preview = unchanged
                    && selected == self.selected
                    && !self.playing
                    && self.preview.is_some();
                if !unchanged {
                    self.project_generation = self.project_generation.wrapping_add(1);
                    self.thumbs.clear(cx);
                    self.curves = None;
                    if let Some(old) = self.preview.take() {
                        cx.drop_image(old, None);
                    }
                }
                self.selected = selected;
                self.playing = false;
                self.seq = Some(seq);
                self.dirty = false;
                if !reuse_preview {
                    self.request_preview(cx);
                }
            }
            Msg::Imported(Err(e)) => {
                self.busy = false;
                self.progress = None;
                self.error_toast("载入", &e);
            }
            Msg::Preview(generation, result) => {
                if generation == self.preview_generation {
                    match result {
                        Ok(image) => {
                            if let Some(old) = self.preview.replace(image) {
                                cx.drop_image(old, None);
                            }
                        }
                        Err(error) => self.error_toast("预览", &error),
                    }
                }
            }
            Msg::Thumbs(generation, images) => self.thumbs.finish(generation, images),
            Msg::Progress { done, total, label } => {
                self.busy = true;
                self.progress = Some((done, total, label.clone()));
                self.status = format!("{label}  {done}/{total}");
            }
            Msg::Render(ev) => match ev {
                RenderEvent::Stage(s) => {
                    self.status = s.clone();
                    self.progress = Some((0, 1, s));
                }
                RenderEvent::Progress { done, total, stage } => {
                    self.status = format!("{stage}  {done}/{total}");
                    self.progress = Some((done, total, stage));
                }
                RenderEvent::Finished { output, count, .. } => {
                    self.render_running = false;
                    self.busy = false;
                    self.progress = None;
                    self.last_render = Some(output.clone());
                    self.status = format!("渲染完成：{count} 帧");
                    if let Some(seq) = &mut self.seq {
                        seq.workflow.stage = crate::core::model::WorkflowStage::Finished;
                        self.mark_dirty();
                    }
                    self.toast = Some((format!("已输出 {}", output.display()), Instant::now()));
                }
                RenderEvent::Failed(e) => {
                    self.render_running = false;
                    self.busy = false;
                    self.progress = None;
                    self.error_toast("渲染", &e);
                }
            },
            Msg::RenderFailed(e) => {
                self.render_running = false;
                self.busy = false;
                self.progress = None;
                self.error_toast("渲染", &e);
            }
            Msg::OutputPath(path) => {
                if let Some(seq) = &mut self.seq {
                    seq.render.output_path = Some(path);
                }
                self.mark_dirty();
                self.toast = Some(("已设置输出路径".into(), Instant::now()));
            }
            Msg::Ffmpeg(ev) => match ev {
                InstallEvent::Stage(stage) => {
                    self.ffmpeg_install = Some((stage.clone(), 0.0));
                    self.status = stage;
                }
                InstallEvent::Progress {
                    stage,
                    downloaded,
                    total,
                } => {
                    let pct = total
                        .filter(|t| *t > 0)
                        .map(|t| downloaded as f32 / t as f32)
                        .unwrap_or(0.0);
                    self.ffmpeg_install = Some((format!("{stage} {:.0}%", pct * 100.0), pct));
                }
                InstallEvent::Finished(result) => {
                    self.ffmpeg_busy = false;
                    self.ffmpeg_install = None;
                    self.refresh_ffmpeg();
                    match result {
                        Ok(v) => {
                            self.status = format!("FFmpeg {v} 已安装");
                            self.toast = Some((format!("FFmpeg {v} 已就绪"), Instant::now()));
                        }
                        Err(e) => {
                            self.status = "FFmpeg 安装失败".into();
                            self.error_toast("FFmpeg 安装", &e);
                        }
                    }
                }
            },
            Msg::DeflickerDone { seq, before, after } => {
                self.seq = Some(*seq);
                self.deflicker_result = Some((before, after));
                self.busy = false;
                self.mark_dirty();
                self.status = format!("去闪烁完成：闪烁指数 {before:.2} → {after:.2}");
                self.request_preview(cx);
            }
        }
    }

    fn import(&mut self, folder: PathBuf, _cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.dirty {
            self.save_now();
            if self.dirty {
                return;
            }
        }
        self.busy = true;
        self.status = format!("正在分析 {}", folder.display());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let existing = Sequence::load(&folder)
                .inspect_err(|e| log::warn!("读取已有项目失败: {e:#}"))
                .ok()
                .flatten();
            let last_report = std::sync::Mutex::new(Instant::now());
            let result = import_folder(
                &folder,
                existing,
                Some(&|done, total, name| {
                    let mut last = last_report.lock().unwrap();
                    if last.elapsed() < Duration::from_millis(60) {
                        return;
                    }
                    *last = Instant::now();
                    let _ = tx.send_blocking(Msg::Progress {
                        done,
                        total,
                        label: name.to_string(),
                    });
                }),
            )
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send_blocking(Msg::Imported(result));
        });
    }

    fn sequence_changed(&mut self, selected: usize, cx: &mut Context<Self>) {
        self.selected = selected;
        self.playing = false;
        self.before_agent = None;
        self.deflicker_result = None;
        self.last_render = None;
        self.project_generation = self.project_generation.wrapping_add(1);
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.thumbs.clear(cx);
        if let Some(old) = self.preview.take() {
            cx.drop_image(old, None);
        }
        self.mark_dirty();
        self.request_preview(cx);
        cx.notify();
    }

    fn remove_image(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = &mut self.seq else { return };
        let Some(name) = seq.exclude_image(index) else {
            return;
        };
        let selected = if index < self.selected {
            self.selected - 1
        } else {
            self.selected.min(seq.images.len().saturating_sub(1))
        };
        self.sequence_changed(selected, cx);
        self.status = format!("已将 {name} 移出序列，原文件保留");
        self.toast = Some(("已移出序列，可在左侧恢复".into(), Instant::now()));
        cx.notify();
    }

    fn restore_images(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = &mut self.seq else { return };
        let selected_name = seq
            .images
            .get(self.selected)
            .map(|image| image.file_name.clone());
        let restored = seq.restore_excluded();
        if restored == 0 {
            self.toast = Some((
                "没有可恢复的文件，请检查原文件是否存在".into(),
                Instant::now(),
            ));
            cx.notify();
            return;
        }
        let selected = selected_name
            .and_then(|name| seq.images.iter().position(|image| image.file_name == name))
            .unwrap_or(0);
        self.sequence_changed(selected, cx);
        self.status = format!("已恢复 {restored} 张图像");
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(seq) = &self.seq {
            if index >= seq.images.len() {
                return;
            }
        }
        self.selected = index;
        if !self.playing {
            self.request_preview(cx);
        }
        cx.notify();
    }

    fn request_preview(&mut self, _cx: &mut Context<Self>) {
        let Some(seq) = &self.seq else { return };
        let Some(image) = seq.images.get(self.selected) else {
            return;
        };
        self.preview_generation = self.preview_generation.wrapping_add(1);
        let _ = self.preview_jobs.force_send(images::PreviewJob {
            project: self.project_generation,
            thumb: image.thumb_path(&seq.folder),
            generation: self.preview_generation,
            path: image.path(&seq.folder),
            adj: if self.original_view {
                Default::default()
            } else {
                image.adj.clone()
            },
        });
    }

    fn mark_dirty(&mut self) {
        self.previous_keys = None;
        self.dirty = true;
        self.curves = None;
    }

    fn save_now(&mut self) {
        let Some(seq) = &mut self.seq else { return };
        match seq.save() {
            Ok(()) => {
                self.dirty = false;
                self.last_save = Instant::now();
            }
            Err(e) => {
                self.last_save = Instant::now();
                self.error_toast("保存", &format!("{e:#}"));
            }
        }
    }

    fn set_adjustment(&mut self, col: AdjustColumn, value: f32, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let auto_key = self.auto_keyframe;
        let Some(seq) = &mut self.seq else { return };
        let Some(im) = seq.images.get_mut(self.selected) else {
            return;
        };
        col.set(&mut im.adj, value);
        self.original_view = false;
        if auto_key {
            im.keyframe = true;
        }
        self.mark_dirty();
        self.request_preview(cx);
        cx.notify();
    }

    pub fn focus_workspace(&self, window: &mut Window) {
        if let Some(dialog) = &self.settings {
            dialog.focus.focus(window);
        } else {
            self.workspace_focus.focus(window);
        }
    }

    fn handle_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.is_some()
            || self.prompt_focus.is_focused(window)
            || self.search_focus.is_focused(window)
            || self.key_count_focus.is_focused(window)
            || event.is_held
        {
            return;
        }
        let Some(action) = self.shortcuts.action(&event.keystroke).map(str::to_owned) else {
            return;
        };
        cx.stop_propagation();
        match action.as_str() {
            "open" => self.handle(Msg::PickFolder, cx),
            "save" => {
                self.save_now();
                cx.notify();
            }
            "previous" => {
                if self.selected > 0 {
                    self.select(self.selected - 1, cx);
                }
            }
            "next" => {
                if self
                    .seq
                    .as_ref()
                    .is_some_and(|s| self.selected + 1 < s.images.len())
                {
                    self.select(self.selected + 1, cx);
                }
            }
            "first" => {
                if self.seq.as_ref().is_some_and(|s| !s.images.is_empty()) {
                    self.select(0, cx);
                }
            }
            "last" => {
                if let Some(index) = self
                    .seq
                    .as_ref()
                    .and_then(|s| s.images.len().checked_sub(1))
                {
                    self.select(index, cx);
                }
            }
            "play" => {
                if self.seq.as_ref().is_some_and(|s| !s.images.is_empty()) {
                    self.playing = !self.playing;
                    if self.playing {
                        let _ = self.tx.try_send(Msg::Wake);
                    } else {
                        self.request_preview(cx);
                    }
                    self.last_play = Instant::now();
                    cx.notify();
                }
            }
            "original" => {
                if self.seq.is_some() {
                    self.playing = false;
                    self.original_view = !self.original_view;
                    self.request_preview(cx);
                    cx.notify();
                }
            }
            "keyframe" => self.toggle_keyframe(cx),
            "prev_key" => {
                if let Some(index) = self
                    .seq
                    .as_ref()
                    .and_then(|s| s.prev_keyframe(self.selected))
                {
                    self.select(index, cx);
                }
            }
            "next_key" => {
                if let Some(index) = self
                    .seq
                    .as_ref()
                    .and_then(|s| s.next_keyframe(self.selected))
                {
                    self.select(index, cx);
                }
            }
            "copy" => self.copy_adjustments(cx),
            "paste" => self.paste_adjustments(cx),
            "reset" => self.reset_adjustments(cx),
            "transition" => self.auto_transition(cx),
            "deflicker" => self.apply_deflicker(cx),
            "render" => self.start_render(window, cx),
            "adjust_tab" => {
                self.tab = Tab::Adjust;
                cx.notify();
            }
            "tools_tab" => {
                self.tab = Tab::Tools;
                cx.notify();
            }
            "render_tab" => {
                self.tab = Tab::Render;
                cx.notify();
            }
            "overview" => self.open_settings(settings::Page::Shortcuts, window, cx),
            _ => {}
        }
    }

    fn copy_adjustments(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(image) = self
            .seq
            .as_ref()
            .and_then(|seq| seq.images.get(self.selected))
        {
            self.copied_adjustments = Some(image.adj.clone());
            self.status = "已复制当前帧的调色参数".into();
            cx.notify();
        }
    }

    fn paste_adjustments(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(mut adjustments) = self.copied_adjustments.clone() else {
            self.toast = Some(("请先复制一帧的调色参数".into(), Instant::now()));
            cx.notify();
            return;
        };
        let Some(image) = self
            .seq
            .as_mut()
            .and_then(|seq| seq.images.get_mut(self.selected))
        else {
            return;
        };
        adjustments.deflicker = image.adj.deflicker;
        image.adj = adjustments;
        if self.auto_keyframe {
            image.keyframe = true;
        }
        self.original_view = false;
        self.mark_dirty();
        self.request_preview(cx);
        self.status = "已粘贴调色参数，保留当前帧去闪烁修正".into();
        cx.notify();
    }

    fn reset_adjustments(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(image) = self
            .seq
            .as_mut()
            .and_then(|seq| seq.images.get_mut(self.selected))
        else {
            return;
        };
        image.adj = Default::default();
        self.original_view = false;
        self.mark_dirty();
        self.request_preview(cx);
        self.status = "已重置当前帧调整".into();
        cx.notify();
    }

    fn toggle_keyframe(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = &mut self.seq else { return };
        let Some(im) = seq.images.get_mut(self.selected) else {
            return;
        };
        im.keyframe = !im.keyframe;
        let on = im.keyframe;
        self.mark_dirty();
        self.status = if on {
            "已标记关键帧".into()
        } else {
            "已取消关键帧".into()
        };
        cx.notify();
    }

    fn mark_end_keyframes(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = &mut self.seq else { return };
        let n = seq.images.len();
        if n == 0 {
            return;
        }
        seq.images[0].keyframe = true;
        seq.images[n - 1].keyframe = true;
        self.mark_dirty();
        self.status = "已标记首尾关键帧".into();
        cx.notify();
    }

    fn apply_hg(&mut self, optimize: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(mut seq) = self.seq.clone() else {
            return;
        };
        if seq.images.is_empty() {
            return;
        }
        let (ev, wb, luma) = inputs(&seq);
        let base = HGOptions {
            offset: seq.settings.hg_offset,
            stretch: seq.settings.hg_stretch,
            rotate: seq.settings.hg_rotate,
            reduce_initial: seq.settings.hg_reduce_initial,
        };
        let opts = if optimize {
            let r = optimize_hg(&ev, &wb, &luma, base);
            seq.settings.hg_stretch = (r.opts.stretch * 100.0).round() / 100.0;
            seq.settings.hg_rotate = (r.opts.rotate * 100.0).round() / 100.0;
            self.status = format!(
                "自动优化完成：拉伸 {:.2}，旋转 {:.2}",
                seq.settings.hg_stretch, seq.settings.hg_rotate
            );
            r.opts
        } else {
            base
        };
        let result = apply_hg(&ev, &wb, &luma, opts);
        apply_to_images(&mut seq, &result);
        seq.workflow.hg_wizard = true;
        seq.settings.hg_offset = opts.offset;
        seq.settings.hg_stretch = opts.stretch;
        seq.settings.hg_rotate = opts.rotate;
        self.seq = Some(seq);
        self.mark_dirty();
        self.request_preview(cx);
        cx.notify();
    }

    fn apply_deflicker(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = self.seq.clone() else { return };
        if seq.images.is_empty() {
            return;
        }
        self.busy = true;
        self.status = "正在渲染视觉预览并分析闪烁…".into();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let opts = DeflickerOptions::from(&seq.settings);
            let luma = visual_curve_from_thumbs(&seq);
            let before = flicker_score(&luma);
            let base = vec![0.0f32; luma.len()];
            let r = compute_deflicker(&luma, &base, &opts);
            let after = flicker_score(&r.after);
            let mut seq = seq;
            for (im, ev) in seq.images.iter_mut().zip(r.ev.iter()) {
                im.adj.deflicker = *ev;
            }
            seq.workflow.visual_deflicker = true;
            seq.workflow.deflicker_passes = seq.settings.deflicker_passes;
            let _ = tx.send_blocking(Msg::DeflickerDone {
                seq: Box::new(seq),
                before,
                after,
            });
        });
        cx.notify();
    }

    fn clear_deflicker(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = &mut self.seq else { return };
        for im in &mut seq.images {
            im.adj.deflicker = 0.0;
        }
        seq.workflow.visual_deflicker = false;
        self.deflicker_result = None;
        self.mark_dirty();
        self.request_preview(cx);
        self.status = "已清除去闪烁修正".into();
        cx.notify();
    }

    fn auto_transition(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = &mut self.seq else { return };
        let keys: Vec<bool> = seq.images.iter().map(|i| i.keyframe).collect();
        if keys.iter().filter(|k| **k).count() < 2 {
            self.toast = Some(("至少需要两个关键帧".into(), Instant::now()));
            cx.notify();
            return;
        }
        let mode = seq.settings.transition_mode;
        interpolate_adjustments(&mut seq.images, &keys, mode);
        seq.workflow.auto_transition = true;
        self.mark_dirty();
        self.request_preview(cx);
        self.status = format!(
            "自动过渡完成（{}）",
            if mode == TransitionMode::Smooth {
                "平滑"
            } else {
                "线性"
            }
        );
        cx.notify();
    }

    fn export_xmp(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = self.seq.clone() else { return };
        match xmp::export_all(&seq) {
            Ok(n) => {
                self.status = format!("已写入 {n} 个 XMP 边车文件");
                self.toast = Some((format!("导出了 {n} 个 XMP"), Instant::now()));
            }
            Err(e) => self.error_toast("XMP 导出", &format!("{e:#}")),
        }
        cx.notify();
    }

    fn start_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if ffmpeg::find_ffmpeg().is_none() {
            log::warn!("尚未安装 FFmpeg，无法渲染");
            self.open_settings(settings::Page::Video, window, cx);
            self.toast = Some((
                if ffmpeg::DOWNLOADABLE {
                    "尚未安装 FFmpeg，请等待自动安装或在设置页手动安装"
                } else {
                    "请安装系统 FFmpeg 后重启程序"
                }
                .into(),
                Instant::now(),
            ));
            cx.notify();
            return;
        }
        self.save_now();
        let Some(seq) = self.seq.clone() else { return };
        if seq.images.is_empty() {
            self.toast = Some(("序列中没有图片".into(), Instant::now()));
            cx.notify();
            return;
        }
        let settings = seq.render.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        self.render_running = true;
        self.busy = true;
        self.status = "准备渲染…".into();
        let tx = self.tx.clone();
        let (rtx, rrx) = unbounded::<RenderEvent>();
        let forward_tx = tx.clone();
        std::thread::spawn(move || {
            for ev in rrx {
                let _ = forward_tx.send_blocking(Msg::Render(ev));
            }
        });
        std::thread::spawn(move || {
            if let Err(e) = render_sequence(&seq, &settings, cancel, rtx) {
                let _ = tx.send_blocking(Msg::RenderFailed(format!("{e:#}")));
            }
        });
        cx.notify();
    }

    fn cancel_render(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
            self.status = "正在取消…".into();
            cx.notify();
        }
    }

    fn pick_output(&mut self) {
        let seq = self.seq.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Some(dir) = rfd::FileDialog::new()
                .set_title("选择输出文件夹")
                .pick_folder()
            {
                if let Some(seq) = seq {
                    let name = default_output(&seq)
                        .file_name()
                        .map(|s| s.to_owned())
                        .unwrap_or_default();
                    let path = dir.join(name);
                    let _ = tx.send_blocking(Msg::OutputPath(path));
                }
            }
        });
    }

    fn open_output(&mut self) {
        let Some(path) = &self.last_render else {
            return;
        };
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
        #[cfg(windows)]
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn();
        #[cfg(all(not(windows), not(target_os = "macos")))]
        let _ = std::process::Command::new("xdg-open")
            .arg(path.parent().unwrap_or(path))
            .spawn();
    }
}

fn label(s: impl Into<SharedString>, size: f32, color: u32) -> Div {
    div()
        .text_size(px(size))
        .text_color(rgb(color))
        .child(s.into())
}

fn ease_out(ms: u64) -> Animation {
    Animation::new(Duration::from_millis(ms)).with_easing(|t| 1.0 - (1.0 - t).powi(2))
}

fn button(id: &'static str, text: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(32.0))
        .px(px(12.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(6.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .bg(rgb(if primary { ACCENT } else { SURFACE }))
        .text_color(rgb(if primary { ON_ACCENT } else { TEXT_SECONDARY }))
        .border_1()
        .border_color(rgb(if primary { ACCENT } else { BORDER_STRONG }))
        .hover(move |s| {
            if primary {
                s.bg(rgb(ACCENT_HOVER)).border_color(rgb(ACCENT_HOVER))
            } else {
                s.bg(rgb(CONTROL_HOVER)).text_color(rgb(TEXT))
            }
        })
        .child(text)
}

fn icon_button(
    id: &'static str,
    icon_path: &'static str,
    text: &'static str,
    primary: bool,
) -> Stateful<Div> {
    button(id, text, primary).child(crate::ui::icons::icon(
        icon_path,
        13.0,
        if primary { ON_ACCENT } else { TEXT_SECONDARY },
    ))
}

fn small_button(id: &'static str, text: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .text_size(px(10.5))
        .text_color(rgb(TEXT_MUTED))
        .border_1()
        .border_color(rgb(BORDER))
        .hover(|s| s.bg(rgb(CONTROL_HOVER)).text_color(rgb(TEXT)))
        .child(text)
}

fn window_button(
    id: &'static str,
    text: &'static str,
    area: WindowControlArea,
    close: bool,
) -> Stateful<Div> {
    div()
        .window_control_area(area)
        .id(id)
        .w(px(46.0))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(rgb(TEXT_MUTED))
        .hover(move |s| {
            if close {
                s.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff))
            } else {
                s.bg(rgb(CONTROL_HOVER)).text_color(rgb(TEXT))
            }
        })
        .child(text)
}

fn settings_button(id: &'static str, text: &'static str, primary: bool) -> Stateful<Div> {
    button(id, text, primary).h(px(34.0)).px(px(14.0))
}

fn dot(color: u32) -> Div {
    div()
        .size(px(6.0))
        .flex_none()
        .rounded_full()
        .bg(rgb(color))
}

fn switch(on: bool, color: u32) -> Div {
    div()
        .w(px(28.0))
        .h(px(16.0))
        .flex_none()
        .rounded_full()
        .p(px(2.0))
        .bg(rgb(if on { color } else { TRACK }))
        .flex()
        .child(
            div()
                .size(px(12.0))
                .rounded_full()
                .bg(rgb(if on { 0xf4f7fa } else { TEXT_MUTED }))
                .when(on, |el| el.ml(px(12.0))),
        )
}

fn workflow_step(text: impl Into<SharedString>, active: bool, done: bool) -> Div {
    let (dot_color, text_color) = if done {
        (SUCCESS, TEXT_SECONDARY)
    } else if active {
        (ACCENT, TEXT)
    } else {
        (TEXT_FAINT, TEXT_MUTED)
    };
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(dot(dot_color))
        .child(label(text, 10.0, text_color))
}

fn divider_v() -> Div {
    div().w(px(1.0)).h(px(12.0)).flex_none().bg(rgb(BORDER))
}

impl TimelapseApp {
    fn title_bar(&self) -> Div {
        let on_mac = cfg!(target_os = "macos");
        let seq_name = self
            .seq
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_default();
        let drag = div()
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px_3()
            .when(on_mac, |el| el.pl(px(78.0)))
            .window_control_area(WindowControlArea::Drag)
            .child(label("延时摄影助手", 10.5, TEXT_FAINT))
            .when(!seq_name.is_empty(), |el| {
                el.child(div().size(px(3.0)).rounded_full().bg(rgb(TEXT_FAINT)))
                    .child(label(seq_name, 10.5, TEXT_MUTED))
            });
        div()
            .h(px(34.0))
            .flex_none()
            .flex()
            .items_center()
            .bg(rgb(CANVAS))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(drag)
            .when(!on_mac, |el| {
                el.child(window_button("win-min", "–", WindowControlArea::Min, false))
                    .child(window_button("win-max", "□", WindowControlArea::Max, false))
                    .child(window_button(
                        "win-close",
                        "✕",
                        WindowControlArea::Close,
                        true,
                    ))
            })
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> Div {
        let image_count = self.seq.as_ref().map(|s| s.images.len()).unwrap_or(0);
        let keyframes = self
            .seq
            .as_ref()
            .map(|s| s.images.iter().filter(|i| i.keyframe).count())
            .unwrap_or(0);
        let wf = self
            .seq
            .as_ref()
            .map(|s| s.workflow.clone())
            .unwrap_or_default();
        let loaded = image_count > 0;
        div()
            .h(px(58.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.0))
            .px_4()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                icon_button(
                    "open-folder",
                    crate::ui::icons::FOLDER,
                    "打开文件夹",
                    !loaded,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.handle(Msg::PickFolder, cx);
                    cx.notify();
                })),
            )
            .when(loaded, |el| {
                el.child(
                    icon_button("save-project", crate::ui::icons::SAVE, "保存", false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.save_now();
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    icon_button("refresh-seq", crate::ui::icons::REFRESH, "重新扫描", false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(seq) = &this.seq {
                                let folder = seq.folder.clone();
                                this.import(folder, cx);
                            }
                        })),
                )
            })
            .child(div().flex_1())
            .when(loaded, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(14.0))
                        .child(label("流程", 9.0, TEXT_FAINT))
                        .child(workflow_step("初始化", true, true))
                        .child(workflow_step(
                            format!("关键帧 {keyframes}"),
                            keyframes > 0,
                            keyframes > 0,
                        ))
                        .child(workflow_step("HG 向导", wf.hg_wizard, wf.hg_wizard))
                        .child(workflow_step(
                            "自动过渡",
                            wf.auto_transition,
                            wf.auto_transition,
                        ))
                        .child(workflow_step(
                            "去闪烁",
                            wf.visual_deflicker,
                            wf.visual_deflicker,
                        ))
                        .child(workflow_step(
                            "渲染",
                            wf.stage == crate::core::model::WorkflowStage::Finished,
                            wf.stage == crate::core::model::WorkflowStage::Finished,
                        )),
                )
            })
            .when(loaded, |el| {
                el.child(
                    icon_button("render-top", crate::ui::icons::FILM, "渲染视频", true).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.start_render(window, cx);
                        }),
                    ),
                )
            })
            .child(divider_v())
            .child(
                div()
                    .id("open-settings")
                    .size(px(30.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(if self.settings.is_some() {
                        ACCENT_LINE
                    } else {
                        BORDER
                    }))
                    .bg(rgb(if self.settings.is_some() {
                        ACCENT_SOFT
                    } else {
                        SURFACE
                    }))
                    .hover(|s| s.bg(rgb(CONTROL_HOVER)).border_color(rgb(BORDER_STRONG)))
                    .child(crate::ui::icons::icon(
                        crate::ui::icons::SETTINGS,
                        15.0,
                        if self.settings.is_some() {
                            ACCENT
                        } else {
                            TEXT_SECONDARY
                        },
                    ))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_settings(settings::Page::Api, window, cx);
                        cx.notify();
                    })),
            )
    }

    fn ffmpeg_ok(&self) -> bool {
        self.ffmpeg_status.path.is_some()
    }

    fn refresh_ffmpeg(&mut self) {
        self.ffmpeg_versions = ffmpeg::managed_versions();
        self.ffmpeg_status = ffmpeg::status();
    }

    fn spawn_install(
        &mut self,
        task: impl FnOnce(crossbeam_channel::Sender<InstallEvent>) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.ffmpeg_busy {
            return;
        }
        self.ffmpeg_busy = true;
        self.ffmpeg_install = Some(("准备组件".into(), 0.0));
        self.status = "正在准备 FFmpeg 组件…".into();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (etx, erx) = unbounded();
            let worker = std::thread::spawn(move || task(etx));
            for ev in erx {
                let _ = tx.send_blocking(Msg::Ffmpeg(ev));
            }
            if worker.join().is_err() {
                let _ = tx.send_blocking(Msg::Ffmpeg(InstallEvent::Finished(Err(
                    "安装线程异常".into()
                ))));
            }
        });
        cx.notify();
    }

    fn video_settings(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let status = &self.ffmpeg_status;
        let source = match status.source.as_str() {
            "managed" => "内置组件",
            "system" => "系统 FFmpeg",
            "env" => "环境变量",
            _ => "未安装",
        };
        let version = status.version.clone().unwrap_or_else(|| "—".into());
        let path = status
            .path
            .as_ref()
            .map(|p| short_path(p, 30))
            .unwrap_or_else(|| "—".into());
        let progress = self.ffmpeg_install.as_ref().map(|(stage, pct)| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label(stage.clone(), 10.0, ACCENT))
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(rgb(CONTROL))
                        .child(
                            div()
                                .h_full()
                                .w(px(300.0 * pct.clamp(0.0, 1.0)))
                                .rounded_full()
                                .bg(rgb(ACCENT)),
                        ),
                )
        });

        let mut versions = div().flex().flex_col().gap_1();
        if self.ffmpeg_versions.is_empty() {
            versions = versions.child(label("尚未安装内置版本", 10.0, TEXT_MUTED));
        }
        for v in &self.ffmpeg_versions {
            let is_selected =
                status.source == "managed" && status.version.as_deref() == Some(v.version.as_str());
            let use_version = v.version.clone();
            let del_version = v.version.clone();
            let src = match v.source.as_str() {
                "system" => "系统导入",
                "zip" => "ZIP",
                "download" => "下载",
                other => other,
            };
            versions = versions.child(
                div()
                    .id(SharedString::from(format!("ffver-{}", v.version)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .px_2()
                    .rounded_sm()
                    .bg(rgb(if is_selected { 0x1b2c44 } else { CONTROL }))
                    .child(label(
                        v.version.clone(),
                        11.0,
                        if is_selected { ACCENT } else { TEXT },
                    ))
                    .child(label(src.to_string(), 9.5, TEXT_MUTED))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id(SharedString::from(format!("ffuse-{}", v.version)))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_xs()
                            .bg(rgb(if is_selected {
                                ACCENT_SOFT
                            } else {
                                CONTROL_HOVER
                            }))
                            .text_color(rgb(if is_selected { ACCENT } else { TEXT }))
                            .child(if is_selected { "使用中" } else { "使用" })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Err(e) = ffmpeg::select(Some(&use_version)) {
                                    this.error_toast("切换", &format!("{e:#}"));
                                }
                                this.refresh_ffmpeg();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("ffdel-{}", v.version)))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_xs()
                            .bg(rgb(DANGER_SOFT))
                            .text_color(rgb(DANGER))
                            .child("卸载")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Err(e) = ffmpeg::uninstall(&del_version) {
                                    this.error_toast("卸载", &format!("{e:#}"));
                                }
                                this.refresh_ffmpeg();
                                cx.notify();
                            })),
                    ),
            );
        }

        let install = |id, title, url: &'static str| {
            settings_button(id, title, false)
                .flex_1()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.spawn_install(
                        move |tx| {
                            let result = ffmpeg::download_and_install(url, tx.clone())
                                .map(|version| version.version)
                                .map_err(|e| format!("{e:#}"));
                            let _ = tx.send(InstallEvent::Finished(result));
                        },
                        cx,
                    );
                }))
        };
        let sources = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(install("ff-mirror", "镜像安装", ffmpeg::MIRROR_URL))
                    .child(install("ff-download", "下载最新版", ffmpeg::LATEST_URL)),
            )
            .child(
                div().flex().gap_2().child(
                    settings_button("ff-zip", "从压缩包安装", false)
                        .flex_1()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.spawn_install(
                                |tx| {
                                    let picked = rfd::FileDialog::new()
                                        .set_title("选择 FFmpeg 压缩包")
                                        .add_filter("压缩包", &["zip", "tgz", "gz"])
                                        .pick_file();
                                    let result = match picked {
                                        Some(path) => ffmpeg::install_from_archive(
                                            &path,
                                            "zip",
                                            Some(tx.clone()),
                                        )
                                        .map(|v| v.version)
                                        .map_err(|e| format!("{e:#}")),
                                        None => Err("已取消".into()),
                                    };
                                    let _ = tx.send(InstallEvent::Finished(result));
                                },
                                cx,
                            );
                        })),
                ),
            );
        let mut content = children![
            label("视频组件", 16., TEXT).font_weight(FontWeight::SEMIBOLD),
            section_card(
                "当前 FFmpeg",
                children![
                    info_row("版本", version),
                    info_row("来源", source),
                    info_row("可执行文件", path),
                    div().flex().gap_2().child(
                        settings_button("ff-open", "打开组件目录", false)
                            .flex_1()
                            .on_click(cx.listener(|_, _: &ClickEvent, _, _| {
                                let opener = if cfg!(target_os = "macos") {
                                    "open"
                                } else if cfg!(windows) {
                                    "explorer"
                                } else {
                                    "xdg-open"
                                };
                                let _ = std::process::Command::new(opener)
                                    .arg(ffmpeg::components_root())
                                    .spawn();
                            }))
                    )
                ]
            ),
            section_card("已安装版本", children![versions]),
        ];
        if let Some(progress) = progress {
            content.push(progress.into_any_element());
        } else if !self.ffmpeg_busy {
            if ffmpeg::DOWNLOADABLE {
                content.push(section_card("安装", children![sources]).into_any_element());
            } else if status.path.is_none() {
                content.push(
                    label(
                        "请通过系统软件包管理器安装 FFmpeg 后重启。",
                        12.,
                        TEXT_MUTED,
                    )
                    .into_any_element(),
                );
            }
        }
        content
    }

    fn left_panel(&self, cx: &mut Context<Self>) -> Div {
        let (name, folder, count, excluded) = match &self.seq {
            Some(seq) => (
                seq.name.clone(),
                seq.folder.display().to_string(),
                seq.images.len(),
                seq.excluded_images.len(),
            ),
            None => ("未载入序列".into(), String::new(), 0, 0),
        };
        let query = self.image_search.trim().to_lowercase();
        let filtered: Vec<usize> = self
            .seq
            .as_ref()
            .map(|seq| {
                seq.images
                    .iter()
                    .enumerate()
                    .filter(|(_, image)| {
                        query.is_empty() || image.file_name.to_lowercase().contains(&query)
                    })
                    .map(|(index, _)| index)
                    .collect()
            })
            .unwrap_or_default();
        let matched = filtered.len();
        let entity = cx.entity();
        let list = if matched > 0 {
            uniform_list(
                "image-list",
                matched,
                cx.processor(
                    move |this: &mut TimelapseApp,
                          range: std::ops::Range<usize>,
                          window: &mut Window,
                          cx: &mut Context<TimelapseApp>| {
                        let mut rows = Vec::with_capacity(range.len());
                        if let Some(seq) = &this.seq {
                            this.thumbs.load_visible(
                                seq,
                                range.clone(),
                                &filtered,
                                this.selected,
                                this.playing,
                                window,
                                cx,
                                &this.tx,
                            );
                            for position in range {
                                let Some(&ix) = filtered.get(position) else {
                                    continue;
                                };
                                let im = &seq.images[ix];
                                let selected = ix == this.selected;
                                let thumb = this.thumbs.get(ix);
                                let select_entity = entity.clone();
                                let remove_entity = entity.clone();
                                rows.push(
                                    div()
                                        .id(("image-row", ix))
                                        .h(px(86.))
                                        .px_2()
                                        .py_1()
                                        .flex_none()
                                        .child(
                                            div()
                                                .id(("image-card", ix))
                                                .h_full()
                                                .w_full()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .p_1()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(rgb(if selected {
                                                    ACCENT_LINE
                                                } else {
                                                    BORDER
                                                }))
                                                .bg(rgb(if selected { SELECTION } else { SURFACE }))
                                                .hover(|s| {
                                                    s.bg(rgb(if selected {
                                                        ACCENT_SOFT
                                                    } else {
                                                        CONTROL
                                                    }))
                                                })
                                                .cursor_pointer()
                                                .child(
                                                    div()
                                                        .w(px(88.))
                                                        .h(px(64.))
                                                        .flex_none()
                                                        .rounded_sm()
                                                        .overflow_hidden()
                                                        .bg(rgb(0x090b0e))
                                                        .when_some(thumb, |el, image| {
                                                            el.child(
                                                                img(ImageSource::Render(image))
                                                                    .w_full()
                                                                    .h_full()
                                                                    .object_fit(ObjectFit::Cover),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.))
                                                        .h_full()
                                                        .flex()
                                                        .flex_col()
                                                        .justify_center()
                                                        .gap_1()
                                                        .child(
                                                            div().w_full().overflow_hidden().child(
                                                                label(
                                                                    im.file_name.clone(),
                                                                    11.5,
                                                                    TEXT,
                                                                )
                                                                .truncate(),
                                                            ),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex()
                                                                .items_center()
                                                                .gap_2()
                                                                .child(label(
                                                                    format!("#{:04}", ix + 1),
                                                                    10.,
                                                                    if selected {
                                                                        ACCENT
                                                                    } else {
                                                                        TEXT_MUTED
                                                                    },
                                                                ))
                                                                .when(im.keyframe, |el| {
                                                                    el.child(label(
                                                                        "◆ 关键帧",
                                                                        10.,
                                                                        WARNING,
                                                                    ))
                                                                })
                                                                .when(im.error.is_some(), |el| {
                                                                    el.child(label(
                                                                        "预览异常",
                                                                        10.,
                                                                        DANGER,
                                                                    ))
                                                                }),
                                                        )
                                                        .child(label(
                                                            format!(
                                                                "{:+.2} EV  ·  L {:.2}",
                                                                im.adj.total_ev(),
                                                                im.luma
                                                            ),
                                                            10.,
                                                            TEXT_MUTED,
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .id(("remove-image", ix))
                                                        .size(px(26.))
                                                        .flex_none()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .rounded_md()
                                                        .text_color(rgb(TEXT_MUTED))
                                                        .hover(|style| {
                                                            style
                                                                .bg(rgb(0x483034))
                                                                .text_color(rgb(DANGER))
                                                        })
                                                        .child("×")
                                                        .on_click(move |_, _, cx| {
                                                            cx.stop_propagation();
                                                            remove_entity.update(
                                                                cx,
                                                                |this: &mut TimelapseApp, cx| {
                                                                    this.remove_image(ix, cx)
                                                                },
                                                            );
                                                        }),
                                                )
                                                .on_click(move |_, _, cx| {
                                                    select_entity.update(
                                                        cx,
                                                        |this: &mut TimelapseApp, cx| {
                                                            this.select(ix, cx)
                                                        },
                                                    );
                                                }),
                                        ),
                                );
                            }
                        }
                        rows
                    },
                ),
            )
            .size_full()
            .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(label(
                    if count == 0 {
                        "尚未载入图像"
                    } else {
                        "没有匹配的图片"
                    },
                    12.,
                    TEXT_MUTED,
                ))
                .child(label(
                    if count == 0 && excluded > 0 {
                        "可使用上方按钮恢复移出的图片"
                    } else if count > 0 {
                        "试试其他文件名"
                    } else {
                        "打开文件夹开始编辑"
                    },
                    10.5,
                    TEXT_FAINT,
                ))
                .when(self.seq.is_none(), |el| {
                    el.child(
                        icon_button("empty-open", crate::ui::icons::FOLDER, "打开文件夹", false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.handle(Msg::PickFolder, cx)
                            })),
                    )
                })
                .into_any_element()
        };
        let search_entity = cx.entity();
        let focus = self.search_focus.clone();
        let search_active = self.search_focus.clone();
        let text = if self.image_search.is_empty() {
            "搜索图片文件名".to_string()
        } else {
            self.image_search.clone()
        };
        let empty = self.image_search.is_empty();
        div()
            .w(px(322.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex_none()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(label("图片序列", 13., TEXT).font_weight(FontWeight::SEMIBOLD))
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(rgb(CONTROL))
                                    .child(label(format!("{count} 张"), 10., TEXT_MUTED)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .child(label(name, 12., TEXT).truncate()),
                    )
                    .when(!folder.is_empty(), |el| {
                        el.child(
                            div()
                                .w_full()
                                .overflow_hidden()
                                .child(label(folder, 9.5, 0x6d7783).truncate()),
                        )
                    })
                    .child(
                        div()
                            .id("image-search")
                            .relative()
                            .h(px(34.))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .rounded_md()
                            .bg(rgb(CANVAS))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .cursor_text()
                            .track_focus(&self.search_focus)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                    this.search_focus.focus(window);
                                    let end = this.image_search.len();
                                    this.search_selection = end..end;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                this.search_key_down(event, window, cx)
                            }))
                            .child(label("⌕", 17., TEXT_MUTED))
                            .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(
                                label(text, 11.5, if empty { TEXT_MUTED } else { TEXT }).truncate(),
                            ))
                            .when(!empty, |el| {
                                el.child(
                                    div()
                                        .id("clear-image-search")
                                        .size(px(24.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child("×")
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.image_search.clear();
                                                this.search_selection = 0..0;
                                                this.search_marked = None;
                                                this.search_focus.focus(window);
                                                cx.stop_propagation();
                                                cx.notify();
                                            },
                                        )),
                                )
                            })
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, cx| {
                                        if search_active.is_focused(window) {
                                            window.handle_input(
                                                &focus,
                                                ElementInputHandler::new(
                                                    bounds,
                                                    search_entity.clone(),
                                                ),
                                                cx,
                                            );
                                        }
                                    },
                                )
                                .absolute()
                                .left_0()
                                .top_0()
                                .size_full(),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(label(
                                if query.is_empty() {
                                    "全部图片".into()
                                } else {
                                    format!("搜索结果 {matched} / {count}")
                                },
                                10.5,
                                TEXT_MUTED,
                            ))
                            .when(excluded > 0, |el| {
                                el.child(
                                    div()
                                        .id("restore-images")
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(CONTROL)))
                                        .child(label(
                                            format!("恢复移出 ({excluded})"),
                                            10.5,
                                            ACCENT,
                                        ))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.restore_images(cx)
                                        })),
                                )
                            }),
                    ),
            )
            .child(div().flex_1().min_h(px(0.)).pt_1().child(list))
    }

    fn center_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let seq = self.seq.as_ref();
        let selected = self.selected;
        let current: Option<&ImageEntry> = seq.and_then(|s| s.images.get(selected));
        let preview_el = if self.playing {
            self.thumbs
                .get(self.selected)
                .map(|image| {
                    img(ImageSource::Render(image))
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                })
                .unwrap_or_else(|| placeholder_preview().into_any_element())
        } else if let Some(p) = &self.preview {
            img(ImageSource::Render(p.clone()))
                .w_full()
                .h_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            placeholder_preview().into_any_element()
        };

        let overlay = current.map(|im| {
            div()
                .absolute()
                .top(px(12.0))
                .left(px(12.0))
                .right(px(12.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .h(px(24.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(5.0))
                        .bg(alpha(0x0b0e12, 0.82))
                        .border_1()
                        .border_color(alpha(0xffffff, 0.08))
                        .child(label(format!("#{:04}", selected + 1), 10.5, TEXT)),
                )
                .child(
                    div()
                        .h(px(24.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(5.0))
                        .bg(alpha(0x0b0e12, 0.82))
                        .border_1()
                        .border_color(alpha(0xffffff, 0.08))
                        .child(label(im.file_name.clone(), 10.5, TEXT_MUTED)),
                )
                .when(im.keyframe, |el| {
                    el.child(
                        div()
                            .h(px(24.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .rounded(px(5.0))
                            .bg(alpha(WARNING_SOFT, 0.88))
                            .border_1()
                            .border_color(alpha(WARNING, 0.22))
                            .child(crate::ui::icons::icon(
                                crate::ui::icons::KEYFRAME,
                                9.0,
                                WARNING,
                            ))
                            .child(label("关键帧", 10.0, WARNING)),
                    )
                })
                .child(div().flex_1())
                .child(
                    div()
                        .h(px(24.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(5.0))
                        .bg(alpha(0x0b0e12, 0.82))
                        .border_1()
                        .border_color(alpha(0xffffff, 0.08))
                        .child(label(
                            format!("{:+.2} EV", im.adj.total_ev()),
                            10.0,
                            if im.adj.total_ev().abs() > 1e-4 {
                                WARNING
                            } else {
                                TEXT_MUTED
                            },
                        ))
                        .child(label(format!("L {:.3}", im.luma), 10.0, TEXT_MUTED)),
                )
        });

        let play_icon = if self.playing {
            crate::ui::icons::PAUSE
        } else {
            crate::ui::icons::PLAY
        };
        let transport = div()
            .h(px(50.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(5.0))
            .px_2()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                icon_button("prev", crate::ui::icons::PREV, "上一帧", false)
                    .h(px(30.0))
                    .px(px(8.0))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if this.selected > 0 {
                            let i = this.selected - 1;
                            this.select(i, cx);
                        }
                    })),
            )
            .child(
                icon_button(
                    "play",
                    play_icon,
                    if self.playing { "暂停" } else { "播放" },
                    true,
                )
                .h(px(30.0))
                .px(px(12.0))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if this.seq.as_ref().is_none_or(|seq| seq.images.is_empty()) {
                        return;
                    }
                    this.playing = !this.playing;
                    if this.playing {
                        let _ = this.tx.try_send(Msg::Wake);
                    }
                    this.last_play = Instant::now();
                    if !this.playing {
                        this.request_preview(cx);
                    }
                    cx.notify();
                })),
            )
            .child(
                icon_button("next", crate::ui::icons::NEXT, "下一帧", false)
                    .h(px(30.0))
                    .px(px(8.0))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(s) = &this.seq {
                            if this.selected + 1 < s.images.len() {
                                let i = this.selected + 1;
                                this.select(i, cx);
                            }
                        }
                    })),
            )
            .when(current.is_some(), |el| {
                el.child(
                    button(
                        "original-view",
                        if self.original_view {
                            "查看调色"
                        } else {
                            "查看原图"
                        },
                        false,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.playing = false;
                        this.original_view = !this.original_view;
                        this.request_preview(cx);
                        cx.notify();
                    })),
                )
            })
            .child(divider_v())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(current.is_some(), |el| {
                        let total = self.seq.as_ref().map(|s| s.images.len()).unwrap_or(0);
                        el.child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(4.0))
                                .child(
                                    label(format!("{:04}", selected + 1), 13.0, TEXT)
                                        .font_weight(FontWeight::MEDIUM),
                                )
                                .child(label(format!("/ {total:04}"), 10.5, TEXT_FAINT)),
                        )
                    }),
            )
            .child(div().flex_1())
            .when(current.is_some(), |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            icon_button(
                                "keyframe",
                                crate::ui::icons::KEYFRAME,
                                "标记关键帧",
                                false,
                            )
                            .h(px(30.0))
                            .px(px(8.0))
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_keyframe(cx)),
                            ),
                        )
                        .child(divider_v())
                        .child(
                            div()
                                .id("prev-kf")
                                .size(px(28.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.0))
                                .bg(rgb(SURFACE))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(rgb(CONTROL_HOVER)).border_color(rgb(BORDER_STRONG))
                                })
                                .child(crate::ui::icons::icon(
                                    crate::ui::icons::PREV,
                                    13.0,
                                    TEXT_MUTED,
                                ))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if let Some(s) = &this.seq {
                                        if let Some(i) = s.prev_keyframe(this.selected) {
                                            this.select(i, cx);
                                        }
                                    }
                                })),
                        )
                        .child(
                            div()
                                .id("next-kf")
                                .size(px(28.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.0))
                                .bg(rgb(SURFACE))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(rgb(CONTROL_HOVER)).border_color(rgb(BORDER_STRONG))
                                })
                                .child(crate::ui::icons::icon(
                                    crate::ui::icons::NEXT,
                                    13.0,
                                    TEXT_MUTED,
                                ))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if let Some(s) = &this.seq {
                                        if let Some(i) = s.next_keyframe(this.selected) {
                                            this.select(i, cx);
                                        }
                                    }
                                })),
                        ),
                )
            });

        let graph = if let Some(seq) = seq {
            crate::ui::graph::graph_view(
                self.curves
                    .get_or_insert_with(|| Arc::new(crate::ui::graph::Curves::new(seq)))
                    .clone(),
                selected,
            )
        } else {
            div()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(label("载入序列后显示亮度曲线", 10.5, TEXT_FAINT))
                .into_any_element()
        };
        let (luma_min, luma_max) = self
            .curves
            .as_ref()
            .map_or((0.0, 0.0), |curves| curves.luma_range);

        div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(CANVAS_DEEP))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .child(preview_el)
                    .children(overlay),
            )
            .child(
                div()
                    .h(px(152.0))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .bg(rgb(CANVAS))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .h(px(32.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(14.0))
                            .px_4()
                            .border_b_1()
                            .border_color(rgb(BORDER))
                            .child(
                                label("亮度 / 曝光曲线", 10.5, TEXT_SECONDARY)
                                    .font_weight(FontWeight::MEDIUM),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div().w(px(10.0)).h(px(2.0)).rounded_full().bg(rgb(ACCENT)),
                                    )
                                    .child(label("亮度", 9.5, TEXT_MUTED)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .w(px(10.0))
                                            .h(px(2.0))
                                            .rounded_full()
                                            .bg(rgb(WARNING)),
                                    )
                                    .child(label("曝光修正", 9.5, TEXT_MUTED)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(crate::ui::icons::icon(
                                        crate::ui::icons::KEYFRAME,
                                        8.0,
                                        WARNING,
                                    ))
                                    .child(label("关键帧", 9.5, TEXT_MUTED)),
                            )
                            .child(div().flex_1())
                            .when(seq.is_some(), |el| {
                                el.child(label(
                                    format!("L {luma_min:.3} – {luma_max:.3}"),
                                    9.5,
                                    TEXT_FAINT,
                                ))
                            }),
                    )
                    .child(div().flex_1().min_h(px(0.0)).px_3().py_2().child(graph)),
            )
            .when(current.is_some(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .bg(rgb(PANEL))
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .child(small_button("quick-copy", "复制调整").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.copy_adjustments(cx)),
                        ))
                        .child(small_button("quick-paste", "粘贴调整").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.paste_adjustments(cx)),
                        ))
                        .child(small_button("quick-reset", "重置当前帧").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.reset_adjustments(cx)),
                        ))
                        .child(
                            small_button("quick-keys", "自动关键帧").on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.tab = Tab::Tools;
                                    this.panel_scroll[Tab::Tools as usize]
                                        .set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                },
                            )),
                        )
                        .child(small_button("quick-transition", "自动过渡").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.auto_transition(cx)),
                        ))
                        .child(small_button("quick-deflicker", "分析并去闪烁").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.apply_deflicker(cx)),
                        )),
                )
            })
            .child(transport)
    }

    fn right_panel(&self, cx: &mut Context<Self>) -> Div {
        let tab_button = |id: &'static str, text: &'static str, t: Tab| {
            let active = self.tab == t;
            div()
                .id(id)
                .relative()
                .flex_1()
                .h(px(40.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(11.5))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(rgb(if active { TEXT } else { TEXT_MUTED }))
                .hover(|s| s.text_color(rgb(TEXT_SECONDARY)))
                .child(text)
                .when(active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .left(px(14.0))
                            .right(px(14.0))
                            .bottom(px(0.0))
                            .h(px(2.0))
                            .rounded_full()
                            .bg(rgb(ACCENT)),
                    )
                })
        };

        let content = match self.tab {
            Tab::Adjust => self.adjust_tab(cx),
            Tab::Tools => self.tools_tab(cx),
            Tab::Render => self.render_tab(cx),
        };

        div()
            .w(px(360.0))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .h(px(41.0))
                    .flex_none()
                    .flex()
                    .px(px(6.0))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        tab_button("tab-adjust", "调整", Tab::Adjust).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Adjust;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        tab_button("tab-tools", "工具", Tab::Tools).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Tools;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        tab_button("tab-render", "渲染", Tab::Render).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Render;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(overlay::scroll_view(
                "right-scroll",
                &self.panel_scroll[self.tab as usize],
                content,
                self.agent_padding(),
            ))
    }

    fn start_agent(&mut self, task: Option<AgentTask>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = self.seq.clone() else {
            return;
        };
        let prompt = self.prompt.clone();
        let selected = self.selected;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        self.playing = false;
        self.original_view = false;
        self.busy = true;
        self.agent_running = true;
        self.agent_status = "准备处理".into();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (events, rx) = unbounded();
            let result = std::thread::scope(|scope| {
                scope.spawn(|| {
                    for event in rx {
                        let _ = tx.send_blocking(Msg::Agent(event));
                    }
                });
                match task {
                    Some(task) => agent::run(seq, selected, task, &prompt, cancel, events),
                    None => agent::resume(&seq, cancel, events),
                }
            });
            let _ = tx.send_blocking(Msg::AgentDone(result.map_err(|e| format!("{e:#}"))));
        });
        cx.notify();
    }

    fn agent_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(seq) = &self.seq else {
            return vec![empty_hint("请先打开图片文件夹")];
        };
        let mut out = Vec::new();
        let prompt = div()
            .id("agent-prompt")
            .track_focus(&self.prompt_focus)
            .min_h(px(78.0))
            .p_3()
            .bg(rgb(CANVAS))
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .focus(|s| s.border_color(rgb(ACCENT)))
            .on_click(
                cx.listener(|this, _: &ClickEvent, window, _| this.prompt_focus.focus(window)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.agent_running {
                    return;
                }
                let key = &event.keystroke;
                if key.modifiers.control && key.key == "v" {
                    if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        this.prompt.push_str(&value);
                    }
                } else if key.modifiers.control && key.key == "a" {
                    this.prompt.clear();
                } else if key.key == "backspace" {
                    this.prompt.pop();
                } else if let Some(text) = &key.key_char {
                    this.prompt.push_str(text);
                }
                this.prompt = this.prompt.chars().take(500).collect();
                cx.notify();
            }))
            .child(label(
                if self.prompt.is_empty() {
                    "输入或粘贴调色要求".to_string()
                } else {
                    self.prompt.clone()
                },
                13.,
                TEXT,
            ));
        let mut controls = children![
            label("发送指令和缩略图统计到模型服务", 11., TEXT_MUTED),
            prompt,
            div()
                .flex()
                .gap_2()
                .child(button("night", "城市夜景", false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.prompt =
                            "保留暖色灯火和深蓝天空，压低高光，提亮暗部，轻微去朦胧".into();
                        cx.notify();
                    }
                )))
                .child(button("natural", "自然色彩", false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.prompt = "保留现场光线和色彩，轻微提亮阴影，减少高光溢出".into();
                        cx.notify();
                    }
                )))
                .child(button("paste", "粘贴", false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            this.prompt = value.chars().take(500).collect();
                            cx.notify();
                        }
                    }
                ))),
            info_row(
                "处理范围",
                format!("{} 张 · 第 {} 张", seq.images.len(), self.selected + 1)
            ),
        ];
        if self.agent_running {
            controls.push(self.render_progress().into_any_element());
            controls.push(
                button("agent-cancel", "取消任务", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_render(cx)))
                    .into_any_element(),
            );
        } else if !self.busy {
            for (id, title, task) in [
                ("agent-preview", "应用调色并预览", AgentTask::Preview),
                ("agent-photo", "导出当前照片", AgentTask::Photo),
                ("agent-video", "一键生成延时视频", AgentTask::Video),
            ] {
                controls.push(
                    button(id, title, task == AgentTask::Video)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.start_agent(Some(task), cx)
                        }))
                        .into_any_element(),
                );
            }
            if agent::can_resume(&seq.folder) {
                controls.push(
                    button("agent-resume", "继续上次任务", false)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.start_agent(None, cx)),
                        )
                        .into_any_element(),
                );
            }
            if self.before_agent.is_some() {
                controls.push(
                    button("undo-agent", "撤销智能调色", false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.seq = this.before_agent.take();
                            this.mark_dirty();
                            this.agent_status = "已恢复上一次调色前的参数".into();
                            this.request_preview(cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
        }
        out.push(section_card("智能调色", controls).into_any_element());
        if !self.agent_status.is_empty() {
            out.push(label(self.agent_status.clone(), 12., TEXT).into_any_element());
        }
        if self.last_render.is_some() {
            out.push(
                button("agent-open", "定位成片", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.open_output()))
                    .into_any_element(),
            );
        }
        out
    }

    fn grade_cards(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use AdjustColumn::*;
        let mut cards = Vec::new();
        for (title, columns) in [
            (
                "质感与细节",
                &[Texture, Clarity, Dehaze, Sharpen, Noise, ColorNoise][..],
            ),
            (
                "参数曲线",
                &[CurveShadows, CurveDarks, CurveLights, CurveHighlights],
            ),
            (
                "分区调色",
                &[
                    ShadowHue, ShadowSat, MidHue, MidSat, LightHue, LightSat, Balance,
                ],
            ),
            ("效果与构图", &[Vignette, Grain, Crop, Angle]),
        ] {
            let rows = columns
                .iter()
                .map(|&col| self.slider_row(cx, col).into_any_element())
                .collect();
            cards.push(section_card(title, rows).into_any_element());
        }
        let mut bands = div().flex().gap_1();
        for (i, color) in [
            0xe85959, 0xf39a45, 0xeacf42, 0x53b673, 0x48c7c2, 0x5284e0, 0x986dec, 0xd86bac,
        ]
        .into_iter()
        .enumerate()
        {
            bands = bands.child(
                div()
                    .id(("band", i))
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .cursor_pointer()
                    .py_1()
                    .gap_1()
                    .rounded_md()
                    .bg(rgb(if i == self.color_band { CONTROL } else { PANEL }))
                    .child(div().size(px(14.)).rounded_full().bg(rgb(color)))
                    .child(label(crate::core::model::COLOR_NAMES[i], 10., TEXT))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.color_band = i;
                        cx.notify();
                    })),
            );
        }
        let mut rows = vec![bands.into_any_element()];
        for i in 0..3 {
            rows.push(
                self.slider_row(cx, Hsl(self.color_band, i))
                    .into_any_element(),
            );
        }
        cards.insert(1, section_card("HSL 色彩混合器", rows).into_any_element());
        cards
    }

    fn adjust_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(seq) = &self.seq else {
            return vec![empty_hint("载入序列后可调整曝光、色彩与关键帧")];
        };
        let Some(im) = seq.images.get(self.selected) else {
            return vec![empty_hint("序列中没有图片，可在左侧恢复移出的图片")];
        };
        let mut out = Vec::new();
        out.push(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    label("单帧调整", 14.0, TEXT).font_weight(FontWeight::SEMIBOLD),
                                )
                                .when(im.keyframe, |el| {
                                    el.child(
                                        div()
                                            .h(px(20.0))
                                            .px(px(6.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(WARNING_SOFT))
                                            .child(crate::ui::icons::icon(
                                                crate::ui::icons::KEYFRAME,
                                                8.0,
                                                WARNING,
                                            ))
                                            .child(label("关键帧", 9.0, WARNING)),
                                    )
                                }),
                        )
                        .child(small_button("reset-adj", "重置").on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.reset_adjustments(cx);
                            },
                        ))),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .min_w(px(0.0))
                                .child(label(
                                    format!("帧 {:04}", self.selected + 1),
                                    9.0,
                                    TEXT_FAINT,
                                ))
                                .child(div().truncate().child(label(
                                    im.file_name.clone(),
                                    11.5,
                                    TEXT_SECONDARY,
                                ))),
                        )
                        .child(
                            div()
                                .id("auto-key-toggle")
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .child(label("调整时标记关键帧", 9.5, TEXT_MUTED))
                                .child(switch(self.auto_keyframe, ACCENT))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.auto_keyframe = !this.auto_keyframe;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        );
        out.push(
            section_card(
                "曝光与白平衡",
                children![
                    self.slider_row(cx, AdjustColumn::Exposure),
                    self.slider_row(cx, AdjustColumn::Temperature),
                    self.slider_row(cx, AdjustColumn::Tint),
                ],
            )
            .into_any_element(),
        );
        out.push(
            section_card(
                "影调",
                children![
                    self.slider_row(cx, AdjustColumn::Contrast),
                    self.slider_row(cx, AdjustColumn::Highlights),
                    self.slider_row(cx, AdjustColumn::Shadows),
                    self.slider_row(cx, AdjustColumn::Whites),
                    self.slider_row(cx, AdjustColumn::Blacks),
                ],
            )
            .into_any_element(),
        );
        out.push(
            section_card(
                "色彩",
                children![
                    self.slider_row(cx, AdjustColumn::Saturation),
                    self.slider_row(cx, AdjustColumn::Vibrance),
                ],
            )
            .into_any_element(),
        );
        out.push(
            div()
                .flex()
                .gap_2()
                .child(
                    button("import-xmp", "导入 XMP", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, _| {
                            if this.busy {
                                return;
                            }
                            let Some(im) = this
                                .seq
                                .as_ref()
                                .and_then(|seq| seq.images.get(this.selected))
                                .cloned()
                            else {
                                return;
                            };
                            let index = this.selected;
                            let tx = this.tx.clone();
                            this.busy = true;
                            std::thread::spawn(move || {
                                let result = rfd::FileDialog::new()
                                    .add_filter("Camera Raw", &["xmp"])
                                    .pick_file()
                                    .ok_or_else(|| "已取消".to_string())
                                    .and_then(|path| {
                                        xmp::read_adjustments(&path, &im).map_err(|e| e.to_string())
                                    });
                                let _ = tx.send_blocking(Msg::Preset(index, result));
                            });
                        },
                    )),
                )
                .child(
                    button("sync-grade", "同步至全序列", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            if this.busy {
                                return;
                            }
                            let Some(seq) = this.seq.as_mut() else {
                                return;
                            };
                            let grade = seq.images[this.selected].adj.clone();
                            for image in &mut seq.images {
                                let correction = image.adj.deflicker;
                                image.adj = grade.clone();
                                image.adj.deflicker = correction;
                            }
                            this.mark_dirty();
                            this.status = "已同步调色参数".into();
                            cx.notify();
                        },
                    )),
                )
                .into_any_element(),
        );
        out.extend(self.grade_cards(cx));
        let keys = seq.images.iter().filter(|i| i.keyframe).count();
        let duration = seq.images.len() as f32 / seq.render.fps.max(1.0);
        let deflicker_applied = seq
            .images
            .iter()
            .filter(|i| i.adj.deflicker.abs() > 1e-5)
            .count();
        let flicker = self
            .deflicker_result
            .map(|(a, b)| format!("{a:.2} → {b:.2}"))
            .unwrap_or_else(|| {
                if deflicker_applied > 0 {
                    format!("已应用（{deflicker_applied} 帧）")
                } else {
                    "未执行".to_string()
                }
            });
        out.push(
            section_card(
                "序列概览",
                children![
                    info_row("图像数量", format!("{} 帧", seq.images.len())),
                    info_row("关键帧", format!("{keys} 个")),
                    info_row("时长 @ {:.0}fps", format!("{:.1} 秒", duration)),
                    info_row(
                        "平均亮度",
                        format!(
                            "{:.3}",
                            seq.images.iter().map(|i| i.luma).sum::<f32>()
                                / seq.images.len().max(1) as f32
                        )
                    ),
                    info_row("去闪烁前后", flicker),
                    info_row(
                        "输出",
                        format!(
                            "{}×{} · {}",
                            seq.render.width,
                            seq.render.height,
                            match seq.render.codec {
                                OutputCodec::H264 => "H.264",
                                OutputCodec::H265 => "H.265",
                                OutputCodec::ProRes => "ProRes",
                            }
                        )
                    ),
                    info_row(
                        "FFmpeg",
                        if self.ffmpeg_ok() {
                            "就绪"
                        } else {
                            "未找到"
                        }
                    ),
                ],
            )
            .into_any_element(),
        );
        out
    }

    fn slider_row(&self, cx: &mut Context<Self>, col: AdjustColumn) -> Stateful<Div> {
        let (min, max, step) = col.range();
        let value = self
            .seq
            .as_ref()
            .and_then(|s| s.images.get(self.selected))
            .map(|im| col.get(&im.adj))
            .unwrap_or(0.0);
        let column_id = AdjustColumn::ALL
            .iter()
            .position(|&item| item == col)
            .unwrap();
        let track = slider_track(
            cx,
            col.label(),
            37,
            (value - min) / (max - min),
            ACCENT,
            move |this, pos, cx| {
                let v = ((min + (max - min) * pos) / step).round() * step;
                this.set_adjustment(col, v, cx);
            },
        );
        let display = if col == AdjustColumn::Angle {
            format!("{value:+.1}°")
        } else if col == AdjustColumn::Exposure {
            format!("{value:+.2}")
        } else {
            format!("{value:+.0}")
        };
        let down = (value - step).max(min);
        let up = (value + step).min(max);
        div()
            .id(("column", column_id))
            .flex()
            .items_center()
            .gap_2()
            .py_0p5()
            .child(
                div()
                    .w(px(58.0))
                    .flex_none()
                    .child(label(col.label(), 11.0, TEXT_MUTED)),
            )
            .child(
                div()
                    .id(("dec", column_id))
                    .size(px(18.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .bg(rgb(CONTROL))
                    .cursor_pointer()
                    .child(label("−", 12.0, TEXT))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_adjustment(col, down, cx);
                    })),
            )
            .child(track)
            .child(
                div()
                    .id(("inc", column_id))
                    .size(px(18.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .bg(rgb(CONTROL))
                    .cursor_pointer()
                    .child(label("+", 12.0, TEXT))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_adjustment(col, up, cx);
                    })),
            )
            .child(
                div()
                    .w(px(42.0))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(label(display, 10.5, TEXT)),
            )
    }

    fn tools_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.seq.as_ref().map_or(true, |seq| seq.images.is_empty()) {
            return vec![empty_hint("载入序列后可使用 HG 向导、自动过渡与去闪烁")];
        }
        vec![
            self.keyframe_card(cx),
            self.hg_card(cx),
            self.transition_card(cx),
            self.deflicker_card(cx),
        ]
    }

    fn apply_keyframes(&mut self, undo: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(seq) = &mut self.seq else { return };
        let mut previous = None;
        let (keys, transitioned) = if undo {
            let Some(snapshot) = self.previous_keys.take() else {
                return;
            };
            snapshot
        } else {
            let count = self.key_count.parse::<usize>().unwrap_or(0);
            if !(2..=seq.images.len()).contains(&count) {
                self.toast = Some((
                    format!("请输入 2 到 {} 之间的关键帧数量", seq.images.len()),
                    Instant::now(),
                ));
                cx.notify();
                return;
            }
            let keys = crate::core::transition::choose_keyframes(&seq.images, count);
            previous = Some((
                seq.images.iter().map(|im| im.keyframe).collect(),
                seq.workflow.auto_transition,
            ));
            (keys, false)
        };
        for (image, key) in seq.images.iter_mut().zip(keys) {
            image.keyframe = key;
        }
        seq.workflow.keyframes = seq.keyframe_indices().len();
        seq.workflow.auto_transition = transitioned;
        self.status = if undo {
            "已恢复上一次的关键帧标记".into()
        } else {
            format!("已自动标记 {} 个关键帧", seq.workflow.keyframes)
        };
        self.mark_dirty();
        self.previous_keys = previous;
        cx.notify();
    }

    fn keyframe_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let seq = self.seq.as_ref().unwrap();
        let total = seq.images.len();
        if total < 2 {
            return section_card(
                "自动关键帧",
                children![label("至少需要两张图片", 11., TEXT_MUTED)],
            )
            .into_any_element();
        }
        let count = self.key_count.parse::<usize>().unwrap_or(0);
        let valid = (2..=total).contains(&count);
        let step = |id, text, increase| {
            button(id, text, false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let value = if increase {
                    count.saturating_add(1)
                } else {
                    count.saturating_sub(1)
                };
                this.key_count = value.clamp(2, total).to_string();
                cx.notify();
            }))
        };
        let input = div()
            .id("key-count")
            .track_focus(&self.key_count_focus)
            .flex_1()
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(rgb(CANVAS))
            .border_1()
            .border_color(rgb(if valid { BORDER } else { DANGER }))
            .focus(|s| s.border_color(rgb(ACCENT)).bg(rgb(ACCENT_SOFT)))
            .cursor_text()
            .child(self.key_count.clone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.key_count_focus.focus(window);
                    this.key_count_selected = true;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                match key.key.as_str() {
                    "escape" => this.focus_workspace(window),
                    "enter" => {
                        this.apply_keyframes(false, cx);
                        this.focus_workspace(window);
                    }
                    "a" if key.modifiers.control => this.key_count_selected = true,
                    "backspace" | "delete" => {
                        if this.key_count_selected || key.key == "delete" {
                            this.key_count.clear();
                        } else {
                            this.key_count.pop();
                        }
                        this.key_count_selected = false;
                    }
                    digit
                        if digit.len() == 1
                            && digit.as_bytes()[0].is_ascii_digit()
                            && !key.modifiers.modified() =>
                    {
                        if this.key_count_selected {
                            this.key_count.clear();
                            this.key_count_selected = false;
                        }
                        if this.key_count.len() < 10 {
                            this.key_count.push_str(digit);
                        }
                    }
                    _ => {}
                }
                cx.stop_propagation();
                cx.notify();
            }));
        section_card(
            "自动关键帧",
            children![
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label("关键帧数量", 12., TEXT))
                    .child(step("keys-minus", "−", false))
                    .child(input)
                    .child(step("keys-plus", "+", true)),
                label(
                    format!(
                        "2–{total} 个，含首尾 · 已标记 {} 个",
                        seq.keyframe_indices().len()
                    ),
                    11.,
                    if valid { TEXT_MUTED } else { DANGER }
                ),
                label(
                    "按亮度、曝光和色彩变化选帧，替换现有标记。",
                    11.,
                    TEXT_MUTED
                ),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("generate-keys", "自动标记", valid && !self.busy)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.apply_keyframes(false, cx)
                            }))
                    )
                    .when(self.previous_keys.is_some(), |el| el.child(
                        button("undo-keys", "撤销标记", false).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| this.apply_keyframes(true, cx)
                        ))
                    ))
            ],
        )
        .into_any_element()
    }

    fn hg_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let seq = self.seq.as_ref().unwrap();
        let s = seq.settings.clone();
        let keys = seq.images.iter().filter(|i| i.keyframe).count();
        section_card_meta(
            "Holy Grail 向导",
            format!("{keys} 关键帧"),
            children![
                label("补偿日转夜拍摄时的相机曝光跳变", 10.0, TEXT_MUTED),
                self.setting_slider(cx, Setting::HgOffset, "偏移", s.hg_offset, -5.0, 5.0, 0.05),
                self.setting_slider(
                    cx,
                    Setting::HgStretch,
                    "拉伸",
                    s.hg_stretch,
                    -1.5,
                    1.5,
                    0.02
                ),
                self.setting_slider(cx, Setting::HgRotate, "旋转", s.hg_rotate, -4.0, 4.0, 0.04),
                self.setting_slider(
                    cx,
                    Setting::HgReduce,
                    "初始平滑",
                    s.hg_reduce_initial,
                    0.0,
                    1.0,
                    0.01
                ),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("hg-auto", "自动优化", true)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.apply_hg(true, cx);
                            })),
                    )
                    .child(
                        button("hg-apply", "应用", false)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.apply_hg(false, cx);
                            })),
                    ),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("hg-ends", "标记首尾关键帧", false)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.mark_end_keyframes(cx);
                            })),
                    )
                    .child(
                        button("hg-reset", "重置", false)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(seq) = &mut this.seq {
                                    seq.settings.hg_offset = 0.0;
                                    seq.settings.hg_stretch = 0.0;
                                    seq.settings.hg_rotate = 0.0;
                                    seq.settings.hg_reduce_initial = 0.5;
                                }
                                cx.notify();
                            })),
                    ),
            ],
        )
        .into_any_element()
    }

    fn transition_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self
            .seq
            .as_ref()
            .map(|s| s.settings.transition_mode)
            .unwrap_or_default();
        section_card(
            "关键帧自动过渡",
            children![
                label("在关键帧之间插值曝光、色温与全部影调参数", 10.0, TEXT_MUTED),
                div()
                    .flex()
                    .gap(px(6.0))
                    .child(
                        choice_button("mode-smooth", "平滑", mode == TransitionMode::Smooth)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(seq) = &mut this.seq {
                                    seq.settings.transition_mode = TransitionMode::Smooth;
                                }
                                this.mark_dirty();
                                cx.notify();
                            })),
                    )
                    .child(
                        choice_button("mode-linear", "线性", mode == TransitionMode::Linear)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(seq) = &mut this.seq {
                                    seq.settings.transition_mode = TransitionMode::Linear;
                                }
                                this.mark_dirty();
                                cx.notify();
                            })),
                    ),
                button("transition-apply", "应用自动过渡", true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.auto_transition(cx),)),
            ],
        )
        .into_any_element()
    }

    fn deflicker_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let seq = self.seq.as_ref().unwrap();
        let s = seq.settings.clone();
        let acc = s.deflicker_accuracy;
        let result_text = self
            .deflicker_result
            .map(|(a, b)| format!("闪烁指数 {:.2} → {:.2}", a, b))
            .unwrap_or_else(|| "尚未执行去闪烁".into());
        section_card(
            "视觉去闪烁",
            children![
                self.setting_slider(
                    cx,
                    Setting::DeflickerSmooth,
                    "平滑度",
                    s.deflicker_smoothing,
                    0.02,
                    1.0,
                    0.01
                ),
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(label("精度", 10.5, TEXT_MUTED).w(px(54.0)).flex_none(),)
                    .child(acc_button(cx, "粗略", DeflickerAccuracy::Coarse, acc).flex_1(),)
                    .child(acc_button(cx, "标准", DeflickerAccuracy::Normal, acc).flex_1(),)
                    .child(acc_button(cx, "精细", DeflickerAccuracy::Fine, acc).flex_1()),
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(28.0))
                    .child(label("多遍", 10.5, TEXT_MUTED).w(px(54.0)).flex_none(),)
                    .child(stepper_button(
                        "passes-dec",
                        "−",
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(seq) = &mut this.seq {
                                seq.settings.deflicker_passes =
                                    seq.settings.deflicker_passes.saturating_sub(1).max(1);
                            }
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .w(px(40.0))
                            .flex_none()
                            .flex()
                            .justify_center()
                            .child(label(
                                format!("{} 遍", s.deflicker_passes),
                                10.5,
                                TEXT_SECONDARY,
                            )),
                    )
                    .child(stepper_button(
                        "passes-inc",
                        "+",
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(seq) = &mut this.seq {
                                seq.settings.deflicker_passes =
                                    (seq.settings.deflicker_passes + 1).min(4);
                            }
                            cx.notify();
                        }),
                    ))
                    .child(div().flex_1())
                    .child(label("恒定模式", 10.5, TEXT_SECONDARY))
                    .child(
                        div()
                            .id("const-toggle")
                            .cursor_pointer()
                            .child(switch(s.deflicker_constant, ACCENT))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(seq) = &mut this.seq {
                                    seq.settings.deflicker_constant =
                                        !seq.settings.deflicker_constant;
                                }
                                this.mark_dirty();
                                cx.notify();
                            })),
                    ),
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(dot(if self.deflicker_result.is_some() {
                        SUCCESS
                    } else {
                        TEXT_FAINT
                    }))
                    .child(label(result_text, 10.0, TEXT_MUTED)),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("deflicker-run", "分析并去闪烁", true)
                            .flex_1()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.apply_deflicker(cx);
                            })),
                    )
                    .child(button("deflicker-clear", "清除", false).flex_1().on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.clear_deflicker(cx);
                        })
                    ),),
                button("xmp-export", "导出 XMP 边车", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.export_xmp(cx),)),
            ],
        )
        .into_any_element()
    }

    fn render_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(seq) = &self.seq else {
            return vec![empty_hint("载入序列后可设置输出尺寸、帧率与编码")];
        };
        let r = seq.render.clone();
        let out = default_output(seq);
        let mut out_el = Vec::new();
        if self.ffmpeg_status.path.is_none() {
            out_el.push(
                section_card(
                    "需要 FFmpeg",
                    children![
                        label(
                            if ffmpeg::DOWNLOADABLE {
                                "未找到 FFmpeg，启动时自动联网安装。"
                            } else {
                                "请安装系统 FFmpeg 后重启程序。"
                            },
                            10.0,
                            TEXT_MUTED
                        ),
                        button("goto-ffmpeg-settings", "前往设置", true).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.open_settings(settings::Page::Video, window, cx);
                            }
                        )),
                    ],
                )
                .into_any_element(),
            );
        }
        out_el.push(
            section_card(
                "输出格式",
                children![
                    resolution_row(&r, cx),
                    preset_fps(&r, cx),
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(label("编码", 11.0, TEXT_MUTED).w(px(58.0)))
                        .child(codec_button(cx, "H.264", OutputCodec::H264, r.codec))
                        .child(codec_button(cx, "H.265", OutputCodec::H265, r.codec))
                        .child(codec_button(cx, "ProRes", OutputCodec::ProRes, r.codec)),
                ],
            )
            .into_any_element(),
        );
        out_el.push(
            section_card(
                "画质与动效",
                children![
                    toggle_row(
                        "高级导出设置",
                        self.advanced_export,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.advanced_export = !this.advanced_export;
                            cx.notify();
                        }),
                    ),
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(
                            self.advanced_export && r.codec != OutputCodec::ProRes,
                            |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(label("码率模式", 11.0, TEXT_MUTED).w(px(58.0)))
                                        .child(rate_button(
                                            cx,
                                            "质量优先",
                                            RateControl::Crf,
                                            r.rate_control,
                                        ))
                                        .child(rate_button(
                                            cx,
                                            "目标码率",
                                            RateControl::Bitrate,
                                            r.rate_control,
                                        )),
                                )
                                .child(if r.rate_control == RateControl::Bitrate {
                                    self.render_slider(
                                        cx,
                                        RenderSetting::Bitrate,
                                        "目标码率",
                                        r.bitrate_mbps,
                                        2.0,
                                        100.0,
                                        1.0,
                                    )
                                } else {
                                    self.render_slider(
                                        cx,
                                        RenderSetting::Quality,
                                        "质量 (CRF)",
                                        r.quality as f32,
                                        10.0,
                                        30.0,
                                        1.0,
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(label("编码预设", 11.0, TEXT_MUTED).w(px(58.0)))
                                        .child(encoder_button(
                                            cx,
                                            "快速",
                                            EncoderPreset::Fast,
                                            r.encoder_preset,
                                        ))
                                        .child(encoder_button(
                                            cx,
                                            "均衡",
                                            EncoderPreset::Balanced,
                                            r.encoder_preset,
                                        ))
                                        .child(encoder_button(
                                            cx,
                                            "高质量",
                                            EncoderPreset::Best,
                                            r.encoder_preset,
                                        )),
                                )
                                .child(label(
                                    if r.rate_control == RateControl::Bitrate {
                                        format!(
                                            "VBR 目标 {:.0} Mbps · 约 {:.1} MB/s",
                                            r.bitrate_mbps,
                                            r.bitrate_mbps / 8.0
                                        )
                                    } else {
                                        format!("CRF {} · 恒定质量", r.quality)
                                    },
                                    10.0,
                                    TEXT_MUTED,
                                ))
                            }
                        )
                        .when(
                            self.advanced_export && r.codec == OutputCodec::ProRes,
                            |el| {
                                el.child(label(
                                    "ProRes 使用 profile 3 固定质量，码率与 CRF 设置不生效。",
                                    10.0,
                                    TEXT_MUTED,
                                ))
                            }
                        )
                        .when(
                            !self.advanced_export && r.codec != OutputCodec::ProRes,
                            |el| {
                                el.child(self.render_slider(
                                    cx,
                                    RenderSetting::Quality,
                                    "质量 (CRF)",
                                    r.quality as f32,
                                    10.0,
                                    30.0,
                                    1.0,
                                ))
                            }
                        ),
                    toggle_row(
                        "运动模糊",
                        r.motion_blur,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(seq) = &mut this.seq {
                                seq.render.motion_blur = !seq.render.motion_blur;
                            }
                            cx.notify();
                        }),
                    ),
                    self.render_slider(
                        cx,
                        RenderSetting::Sharpen,
                        "锐化",
                        r.sharpen,
                        0.0,
                        2.0,
                        0.05
                    ),
                    toggle_row(
                        "写入 XMP 边车",
                        r.write_xmp,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(seq) = &mut this.seq {
                                seq.render.write_xmp = !seq.render.write_xmp;
                            }
                            cx.notify();
                        }),
                    ),
                    toggle_row(
                        "保留输出帧",
                        r.export_frames,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(seq) = &mut this.seq {
                                seq.render.export_frames = !seq.render.export_frames;
                            }
                            cx.notify();
                        }),
                    ),
                ],
            )
            .into_any_element(),
        );
        out_el.push(
            section_card(
                "输出",
                children![
                    label(short_text(&out.display().to_string(), 42), 10.0, TEXT_MUTED),
                    self.render_progress(),
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("pick-output-dir", "输出目录", false)
                                .flex_1()
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, _| this.pick_output()),
                                ),
                        )
                        .child(
                            button("open-output-dir", "打开位置", false)
                                .flex_1()
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, _| this.open_output()),
                                ),
                        ),
                    if self.render_running {
                        button("cancel-render", "取消渲染", false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_render(cx)),
                        )
                    } else {
                        button("start-render", "开始渲染", true).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| this.start_render(window, cx),
                        ))
                    },
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(label("渲染完成", 10.5, TEXT_MUTED))
                        .child(div().size(px(8.0)).rounded_full().bg(rgb(
                            if seq.workflow.stage == crate::core::model::WorkflowStage::Finished {
                                SUCCESS
                            } else {
                                CONTROL
                            }
                        )),),
                ],
            )
            .into_any_element(),
        );
        out_el
    }

    fn render_progress(&self) -> Div {
        let (pct, text) = match &self.progress {
            Some((done, total, stage)) => {
                let pct = if *total > 0 {
                    *done as f32 / *total as f32
                } else {
                    0.0
                };
                (pct, format!("{stage}  {done}/{total}"))
            }
            None if self.agent_running => (0.0, self.agent_status.clone()),
            None if self.render_running => (0.0, "准备中…".to_string()),
            None => (
                0.0,
                if self.last_render.is_some() {
                    "上次渲染已完成".into()
                } else {
                    "尚未渲染".into()
                },
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .h(px(6.0))
                    .rounded_full()
                    .bg(rgb(CONTROL))
                    .child(
                        div()
                            .h_full()
                            .w(px(300.0 * pct))
                            .rounded_full()
                            .bg(rgb(ACCENT)),
                    ),
            )
            .child(label(
                text,
                10.0,
                if self.render_running {
                    ACCENT
                } else {
                    TEXT_MUTED
                },
            ))
    }

    fn setting_slider(
        &self,
        cx: &mut Context<Self>,
        which: Setting,
        name: &'static str,
        value: f32,
        min: f32,
        max: f32,
        step: f32,
    ) -> Div {
        let track = slider_track(
            cx,
            name,
            36,
            (value - min) / (max - min),
            WARNING,
            move |this, pos, cx| {
                this.set_setting(which, min + (max - min) * pos, cx);
            },
        );
        let down = (value - step).max(min);
        let up = (value + step).min(max);
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(58.0))
                    .flex_none()
                    .child(label(name, 11.0, TEXT_MUTED)),
            )
            .child(
                div()
                    .id(("sd", which as usize))
                    .size(px(18.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .bg(rgb(CONTROL))
                    .cursor_pointer()
                    .child("−")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_setting(which, down, cx);
                    })),
            )
            .child(track)
            .child(
                div()
                    .id(("si", which as usize))
                    .size(px(18.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .bg(rgb(CONTROL))
                    .cursor_pointer()
                    .child("+")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_setting(which, up, cx);
                    })),
            )
            .child(
                div()
                    .w(px(42.0))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(label(format!("{value:+.2}"), 10.5, TEXT)),
            )
    }

    fn set_setting(&mut self, which: Setting, value: f32, cx: &mut Context<Self>) {
        if let Some(seq) = &mut self.seq {
            match which {
                Setting::HgOffset => seq.settings.hg_offset = value,
                Setting::HgStretch => seq.settings.hg_stretch = value,
                Setting::HgRotate => seq.settings.hg_rotate = value,
                Setting::HgReduce => seq.settings.hg_reduce_initial = value,
                Setting::DeflickerSmooth => seq.settings.deflicker_smoothing = value,
            }
        }
        self.mark_dirty();
        cx.notify();
    }

    fn render_slider(
        &self,
        cx: &mut Context<Self>,
        which: RenderSetting,
        name: &'static str,
        value: f32,
        min: f32,
        max: f32,
        _step: f32,
    ) -> Div {
        let track = slider_track(
            cx,
            name,
            36,
            (value - min) / (max - min),
            ACCENT,
            move |this, pos, cx| {
                this.set_render_value(which, min + (max - min) * pos, cx);
            },
        );
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(58.0))
                    .flex_none()
                    .child(label(name, 11.0, TEXT_MUTED)),
            )
            .child(track)
            .child(
                div()
                    .w(px(58.0))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(label(
                        match which {
                            RenderSetting::Quality => format!("{value:.0}"),
                            RenderSetting::Sharpen => format!("{value:.1}"),
                            RenderSetting::Bitrate => format!("{value:.0} Mbps"),
                        },
                        10.5,
                        TEXT,
                    )),
            )
    }

    fn set_render_value(&mut self, which: RenderSetting, value: f32, cx: &mut Context<Self>) {
        if let Some(seq) = &mut self.seq {
            match which {
                RenderSetting::Quality => seq.render.quality = value.round() as u32,
                RenderSetting::Sharpen => seq.render.sharpen = value,
                RenderSetting::Bitrate => seq.render.bitrate_mbps = value,
            }
        }
        self.mark_dirty();
        cx.notify();
    }

    fn status_bar(&self) -> Div {
        let (count, fps, folder) = match &self.seq {
            Some(s) => (s.images.len(), s.render.fps, s.folder.display().to_string()),
            None => (0, 25.0, "—".into()),
        };
        let duration = count as f32 / fps.max(1.0);
        let luma = self
            .seq
            .as_ref()
            .and_then(|s| s.images.get(self.selected))
            .map(|i| i.luma)
            .unwrap_or(0.0);
        let ev = self
            .seq
            .as_ref()
            .and_then(|s| s.images.get(self.selected))
            .map(|i| i.adj.total_ev())
            .unwrap_or(0.0);
        let progress = self.progress.as_ref().map(|(done, total, stage)| {
            let pct = if *total > 0 {
                *done as f32 / *total as f32
            } else {
                0.0
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(100.0))
                        .h(px(4.0))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(rgb(CONTROL))
                        .child(
                            div()
                                .h_full()
                                .w(relative(pct.clamp(0.0, 1.0)))
                                .rounded_full()
                                .bg(rgb(ACCENT)),
                        ),
                )
                .child(label(format!("{stage} {:.0}%", pct * 100.0), 10.0, ACCENT))
                .into_any_element()
        });
        let active = self.render_running || self.busy;
        div()
            .h(px(28.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(dot(if active {
                ACCENT
            } else if self.seq.is_some() {
                SUCCESS
            } else {
                TEXT_FAINT
            }))
            .child(label(self.status.clone(), 10.0, TEXT_SECONDARY).truncate())
            .child(div().flex_1())
            .children(progress)
            .child(label(
                format!("{count} 帧 · {duration:.1}s · {fps:.0}fps"),
                10.0,
                TEXT_MUTED,
            ))
            .child(divider_v())
            .child(label(format!("亮度 {luma:.3}"), 10.0, TEXT_MUTED))
            .child(label(format!("EV {ev:+.2}"), 10.0, TEXT_MUTED))
            .child(divider_v())
            .child(label(folder, 10.0, TEXT_FAINT).truncate())
            .when_some(self.toast.clone(), |el, (text, _)| {
                el.child(
                    div()
                        .h(px(20.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .bg(rgb(SELECTION))
                        .child(label(text, 10.0, ACCENT)),
                )
            })
    }
}

#[derive(Clone, Copy)]
enum Setting {
    HgOffset,
    HgStretch,
    HgRotate,
    HgReduce,
    DeflickerSmooth,
}

#[derive(Clone, Copy)]
enum RenderSetting {
    Quality,
    Sharpen,
    Bitrate,
}

fn alpha(hex: u32, a: f32) -> Rgba {
    let mut c = rgb(hex);
    c.a = a;
    c
}

fn section_card(title: &'static str, children: Vec<AnyElement>) -> Div {
    section_card_inner(title, None, children)
}

fn section_card_meta(
    title: &'static str,
    meta: impl Into<SharedString>,
    children: Vec<AnyElement>,
) -> Div {
    section_card_inner(title, Some(meta.into()), children)
}

fn section_card_inner(
    title: &'static str,
    meta: Option<SharedString>,
    children: Vec<AnyElement>,
) -> Div {
    div()
        .w_full()
        .min_w(px(0.0))
        .flex_none()
        .overflow_hidden()
        .p_4()
        .rounded(px(10.0))
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(label(title, 11.5, TEXT_SECONDARY).font_weight(FontWeight::MEDIUM))
                .when_some(meta, |el, meta| el.child(label(meta, 9.5, TEXT_FAINT))),
        )
        .child(div().flex().flex_col().gap(px(10.0)).children(children))
}

fn short_text(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let tail_len = max.saturating_sub(2);
    let head: String = chars.iter().take(1).collect();
    let tail: String = chars[chars.len().saturating_sub(tail_len)..]
        .iter()
        .collect();
    format!("{head}…{tail}")
}

fn short_path(path: &std::path::Path, max: usize) -> String {
    let text = path.display().to_string();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text;
    }
    let tail_len = max.saturating_sub(9);
    let head: String = chars.iter().take(8).collect();
    let tail: String = chars[chars.len().saturating_sub(tail_len)..]
        .iter()
        .collect();
    format!("{head}…{tail}")
}

fn info_row(name: impl ToString, value: impl ToString) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .min_w(px(0.0))
        .child(
            div()
                .w(px(70.0))
                .flex_none()
                .child(label(name.to_string(), 10.0, TEXT_MUTED)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .justify_end()
                .child(label(short_text(&value.to_string(), 32), 10.0, TEXT_SECONDARY).truncate()),
        )
}

fn empty_hint(text: &'static str) -> AnyElement {
    div()
        .w_full()
        .flex_none()
        .py(px(24.0))
        .px_4()
        .rounded(px(10.0))
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .child(label(text, 10.5, TEXT_MUTED))
        .into_any_element()
}

fn placeholder_preview() -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(
            div()
                .size(px(64.0))
                .rounded(px(16.0))
                .bg(rgb(SURFACE))
                .border_1()
                .border_color(rgb(BORDER))
                .flex()
                .items_center()
                .justify_center()
                .child(label("TL", 18.0, ACCENT_LINE).font_weight(FontWeight::BOLD)),
        )
        .child(
            label("打开一个包含照片序列的文件夹", 12.5, TEXT_SECONDARY)
                .font_weight(FontWeight::MEDIUM),
        )
        .child(label(
            "支持 JPEG / PNG / TIFF / RAW（DNG, CR2, CR3, NEF, ARW…）",
            9.5,
            TEXT_FAINT,
        ))
}

fn choice_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .text_size(px(10.5))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .bg(rgb(if active { ACCENT_SOFT } else { SURFACE }))
        .text_color(rgb(if active { ACCENT } else { TEXT_MUTED }))
        .border_1()
        .border_color(rgb(if active { ACCENT_LINE } else { BORDER }))
        .hover(move |s| {
            if active {
                s.bg(rgb(ACCENT_SOFT))
            } else {
                s.bg(rgb(CONTROL_HOVER)).text_color(rgb(TEXT))
            }
        })
        .child(text.into())
}

fn acc_button(
    cx: &mut Context<TimelapseApp>,
    text: &'static str,
    value: DeflickerAccuracy,
    current: DeflickerAccuracy,
) -> Stateful<Div> {
    let active = value == current;
    choice_button(text, text, active).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
        if let Some(seq) = &mut this.seq {
            seq.settings.deflicker_accuracy = value;
        }
        cx.notify();
    }))
}

fn rate_button(
    cx: &mut Context<TimelapseApp>,
    text: &'static str,
    value: RateControl,
    current: RateControl,
) -> Stateful<Div> {
    let active = value == current;
    choice_button(text, text, active).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
        if let Some(seq) = &mut this.seq {
            seq.render.rate_control = value;
        }
        this.mark_dirty();
        cx.notify();
    }))
}

fn encoder_button(
    cx: &mut Context<TimelapseApp>,
    text: &'static str,
    value: EncoderPreset,
    current: EncoderPreset,
) -> Stateful<Div> {
    let active = value == current;
    choice_button(text, text, active).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
        if let Some(seq) = &mut this.seq {
            seq.render.encoder_preset = value;
        }
        this.mark_dirty();
        cx.notify();
    }))
}

fn codec_button(
    cx: &mut Context<TimelapseApp>,
    text: &'static str,
    value: OutputCodec,
    current: OutputCodec,
) -> Stateful<Div> {
    let active = value == current;
    choice_button(text, text, active).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
        if let Some(seq) = &mut this.seq {
            seq.render.codec = value;
            seq.render.format = if value == OutputCodec::ProRes {
                OutputFormat::Mov
            } else {
                OutputFormat::Mp4
            };
        }
        this.mark_dirty();
        cx.notify();
    }))
}

fn resolution_row(r: &RenderSettings, cx: &mut Context<TimelapseApp>) -> Div {
    let mut row = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(label("分辨率", 10.5, TEXT_MUTED).w(px(54.0)).flex_none());
    for (text, w, h) in [
        ("1080p", 1920u32, 1080u32),
        ("4K", 3840, 2160),
        ("竖屏", 1080, 1920),
    ] {
        let active = r.width == w && r.height == h;
        row = row.child(
            choice_button(text, text, active)
                .flex_1()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(seq) = &mut this.seq {
                        seq.render.width = w;
                        seq.render.height = h;
                    }
                    this.mark_dirty();
                    cx.notify();
                })),
        );
    }
    row
}

fn preset_fps(r: &RenderSettings, cx: &mut Context<TimelapseApp>) -> Div {
    let mut row = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(label("帧率", 10.5, TEXT_MUTED).w(px(54.0)).flex_none());
    for fps in [24.0f32, 25.0, 30.0, 60.0] {
        let active = (r.fps - fps).abs() < 0.01;
        row = row.child(
            choice_button(("fps", fps as u32), format!("{fps:.0}"), active)
                .flex_1()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(seq) = &mut this.seq {
                        seq.render.fps = fps;
                    }
                    this.mark_dirty();
                    cx.notify();
                })),
        );
    }
    row
}

fn toggle_row(
    text: &'static str,
    on: bool,
    listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(text)
        .h(px(28.0))
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .child(label(text, 10.5, TEXT_SECONDARY))
        .child(switch(on, ACCENT))
        .on_click(listener)
}

fn stepper_button(
    id: impl Into<ElementId>,
    text: &'static str,
    listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(20.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .text_color(rgb(TEXT_MUTED))
        .hover(|s| s.bg(rgb(CONTROL_HOVER)).text_color(rgb(TEXT)))
        .child(text)
        .on_click(listener)
}

fn slider_track(
    cx: &mut Context<TimelapseApp>,
    id: &'static str,
    segments: usize,
    position: f32,
    color: u32,
    set: impl Fn(&mut TimelapseApp, f32, &mut Context<TimelapseApp>) + 'static,
) -> Stateful<Div> {
    let active = (position.clamp(0., 1.) * (segments - 1) as f32).round() as usize;
    let height = if segments == 37 { 18. } else { 16. };
    let bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::default()));
    let painted = bounds.clone();
    let index = move |bounds: Bounds<Pixels>, x: Pixels| {
        let ratio = f32::from(x - bounds.left()) / f32::from(bounds.size.width).max(1.);
        ((ratio * segments as f32) as usize).min(segments - 1)
    };
    div()
        .id(id)
        .flex_1()
        .h(px(height))
        .cursor_pointer()
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            let i = index(bounds.get(), event.position().x);
            set(this, i as f32 / (segments - 1) as f32, cx);
        }))
        .on_mouse_move(|_, window, _| window.refresh())
        .child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    painted.set(bounds);
                    let hover = hitbox
                        .is_hovered(window)
                        .then(|| index(bounds, window.mouse_position().x));
                    let pitch = bounds.size.width / segments as f32;
                    for i in 0..segments {
                        let h = px(if i == active {
                            height - 2.
                        } else {
                            height * 0.56
                        });
                        let x = bounds.left() + pitch * i as f32;
                        let y = bounds.top() + (bounds.size.height - h) / 2.;
                        let rect = Bounds::new(point(x, y), size((pitch - px(1.)).max(px(1.)), h));
                        let base = if i <= active { color } else { 0x2a313a };
                        let fill_color = if hover == Some(i) { 0x95c7ff } else { base };
                        window.paint_quad(fill(rect, rgb(fill_color)).corner_radii(px(1.)));
                    }
                },
            )
            .size_full(),
        )
}

impl Drop for TimelapseApp {
    fn drop(&mut self) {
        if self.dirty {
            self.save_now();
        }
    }
}

impl Render for TimelapseApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(CANVAS))
            .text_color(rgb(TEXT))
            .font_family("Microsoft YaHei")
            .text_sm()
            .track_focus(&self.workspace_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_shortcut(event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, _| {
                    if this.settings.is_none() {
                        this.workspace_focus.focus(window);
                    }
                }),
            )
            .child(self.title_bar())
            .child(self.top_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .child(self.left_panel(cx))
                    .child(self.center_panel(cx))
                    .child(self.right_panel(cx)),
            )
            .child(self.status_bar())
            .child(self.agent_window(window, cx))
            .when_some(self.settings.as_ref(), |root, dialog| {
                root.child(self.settings_dialog(dialog, window, cx))
            })
    }
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = crate::ui::icons::asset(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        Ok(Some(std::fs::read(path)?.into()))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
