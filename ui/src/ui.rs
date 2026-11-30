//! Everything 风格极简高密度 GUI 主界面：
//! - 单行紧凑顶部搜索栏（防抖即时搜索、历史下拉、内置筛选切换、书签、正则/大小写/全路径开关）
//! - 百万行 60 FPS 虚拟滚动表格（左侧复选框多选、清晰矢量文件/文件夹图标、路径双击只读划词复制、响应式自适应列宽）
//! - 批量右键菜单（勾选后启用批量复制/重命名/删除，单文件专属操作自动置灰屏蔽）
//! - 极窄底部状态栏（命中总数、勾选/选中统计、可点击关闭的激活筛选标签、安全只读状态）

use std::collections::BTreeSet;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use egui::text::LayoutJob;
use egui::{
    Align, Color32, CornerRadius, FontId, Key, Layout, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, TextFormat, ViewportCommand,
};
use egui_extras::{Column, TableBuilder};
use rs_protocol::{Direction, EntryKind, ErrorCode, FileEntry, Highlight, Sort, SortField, TextField};

use crate::actions;
use crate::client::{SearchClient, SearchController, PAGE_SIZE};
use crate::dedup::DedupWindow;
use crate::desktop::{DesktopEvent, DesktopIntegration};
use crate::preview::PreviewPanel;
use crate::query::{BuiltinFilter, QueryState};
use crate::service_launcher::{self, ElevateAction, ServiceScope};
use crate::storage::{Bookmark, PersistedState};

const DEBOUNCE_MS: u64 = 90;
const ROW_HEIGHT: f32 = 20.0;
const WINDOWS_EPOCH_DIFF_SECS: i64 = 11_644_473_600;

struct BatchRenameDialog {
    /// `(原完整路径, 原文件名)`
    targets: Vec<(String, String)>,
    find: String,
    replace: String,
    prefix: String,
    suffix: String,
    add_index: bool,
    single_name: String,
    just_opened: bool,
}

impl BatchRenameDialog {
    fn preview_name(&self, original_name: &str, idx: usize) -> String {
        let replaced = if self.find.is_empty() {
            original_name.to_owned()
        } else {
            original_name.replace(&self.find, &self.replace)
        };
        let (stem, ext_with_dot) = match replaced.rfind('.') {
            Some(pos) if pos > 0 => (&replaced[..pos], &replaced[pos..]),
            _ => (replaced.as_str(), ""),
        };
        let index_part = if self.add_index {
            format!("_{:03}", idx + 1)
        } else {
            String::new()
        };
        format!(
            "{}{}{}{}{}",
            self.prefix, stem, self.suffix, index_part, ext_with_dot
        )
    }

    fn build_plans(&self) -> Vec<(String, String)> {
        if self.targets.len() == 1 {
            return vec![(self.targets[0].0.clone(), self.single_name.trim().to_owned())];
        }
        self.targets
            .iter()
            .enumerate()
            .map(|(i, (full, name))| (full.clone(), self.preview_name(name, i)))
            .collect()
    }
}

struct InlinePathSelect {
    row_idx: u64,
    original: String,
    buffer: String,
    just_opened: bool,
}

pub struct RsSearchApp {
    controller: SearchController,
    desktop: DesktopIntegration,
    persisted: PersistedState,

    query: QueryState,
    dirty_since: Option<Instant>,
    focus_search_next_frame: bool,
    window_visible: bool,
    force_quit: bool,

    selected_rows: BTreeSet<u64>,
    checked_rows: BTreeSet<u64>,
    anchor_row: Option<u64>,
    scroll_to_row: Option<usize>,

    /// 路径列双击进入可放光标、可局部划词但禁止修改的只读选取态
    inline_path_select: Option<InlinePathSelect>,

    batch_rename_dialog: Option<BatchRenameDialog>,
    preview: PreviewPanel,
    dedup: DedupWindow,

    auto_elevate_enabled: bool,
    service_scope: ServiceScope,
    auto_elevate_attempted: bool,
    elevate_rx: Option<mpsc::Receiver<Result<String, String>>>,
    retry_connect_until: Option<Instant>,
    next_retry_at: Option<Instant>,
    last_status_poll: Instant,

    toast_message: Option<(String, Instant)>,
    new_bookmark_name: String,
}

impl RsSearchApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        client: Arc<dyn SearchClient>,
        auto_elevate_enabled: bool,
        service_scope: ServiceScope,
    ) -> Self {
        let controller = SearchController::new(client, cc.egui_ctx.clone());
        let desktop = DesktopIntegration::init(cc.egui_ctx.clone());
        let persisted = PersistedState::load();

        let query = QueryState {
            input: String::new(),
            filter: BuiltinFilter::All,
            use_regex: false,
            case_sensitive: false,
            match_path: false,
            sort: Sort {
                field: SortField::IndexOrder,
                direction: Direction::Asc,
            },
        };

        let mut app = Self {
            controller,
            desktop,
            persisted,
            query,
            dirty_since: None,
            focus_search_next_frame: true,
            window_visible: true,
            force_quit: false,
            selected_rows: BTreeSet::new(),
            checked_rows: BTreeSet::new(),
            anchor_row: None,
            scroll_to_row: None,
            inline_path_select: None,
            batch_rename_dialog: None,
            preview: PreviewPanel::new(),
            dedup: DedupWindow::new(),
            auto_elevate_enabled,
            service_scope,
            auto_elevate_attempted: false,
            elevate_rx: None,
            retry_connect_until: None,
            next_retry_at: None,
            last_status_poll: Instant::now(),
            toast_message: None,
            new_bookmark_name: String::new(),
        };

        if let Some(notice) = app.desktop.init_notice.clone() {
            app.set_toast(notice);
        }

        // 启动后立即拉取初始全量快照（100 万条，零延迟呈现）
        app.trigger_search_now();
        app
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast_message = Some((msg.into(), Instant::now()));
    }

    fn request_elevated_service(&mut self, ctx: &egui::Context) {
        self.run_service_action(
            ctx,
            ElevateAction::RunPortable(self.service_scope.clone()),
            "正在请求管理员授权启动只读索引服务...",
        );
    }

    fn run_service_action(
        &mut self,
        ctx: &egui::Context,
        action: ElevateAction,
        pending_toast: &str,
    ) {
        if self.elevate_rx.is_some() {
            return;
        }
        self.auto_elevate_attempted = true;
        self.set_toast(pending_toast);
        self.elevate_rx = Some(service_launcher::run_elevated_async(action, ctx.clone()));
    }

    fn poll_service_lifecycle(&mut self, ctx: &egui::Context) {
        // 1. 接收后台 UAC 启动结果
        if let Some(rx) = &self.elevate_rx {
            if let Ok(res) = rx.try_recv() {
                self.elevate_rx = None;
                match res {
                    Ok(msg) => {
                        self.set_toast(msg);
                        // 授权通过后自动轮询重连最多 20 秒，等待管道就绪与索引首建完成
                        let now = Instant::now();
                        self.retry_connect_until = Some(now + Duration::from_secs(20));
                        self.next_retry_at = Some(now + Duration::from_millis(500));
                    }
                    Err(err) => {
                        self.set_toast(err);
                        self.retry_connect_until = None;
                        self.next_retry_at = None;
                    }
                }
            }
        }

        // 2. 首次检测到服务未连接时，自动弹一次 UAC 授权拉起服务
        if self.auto_elevate_enabled
            && !self.auto_elevate_attempted
            && self.controller.last_error_code == Some(ErrorCode::VOLUME_UNAVAILABLE)
        {
            self.request_elevated_service(ctx);
            return;
        }

        // 3. 若服务正在构建索引 (INDEX_NOT_READY)，自动延长重连窗口并定时重试
        if self.controller.last_error_code == Some(ErrorCode::INDEX_NOT_READY)
            && self.retry_connect_until.is_none()
        {
            let now = Instant::now();
            self.retry_connect_until = Some(now + Duration::from_secs(30));
            self.next_retry_at = Some(now + Duration::from_millis(500));
        }

        // 4. 若已成功拿到快照，停止自动重试；并周期性检查后端 generation 实现外部变更自动强一致同步
        if self.controller.snapshot.is_some() {
            self.retry_connect_until = None;
            self.next_retry_at = None;
            if let Some(st) = &self.controller.last_status {
                if st.generation > self.controller.generation && !self.controller.is_searching {
                    self.refresh_current_snapshot();
                    return;
                }
            }
            if self.window_visible && !self.controller.is_searching {
                let elapsed = self.last_status_poll.elapsed();
                if elapsed >= Duration::from_millis(1500) {
                    self.last_status_poll = Instant::now();
                    self.controller.refresh_status();
                }
                ctx.request_repaint_after(Duration::from_millis(1500));
            }
            return;
        }

        // 5. 执行定时重连探测
        if let (Some(until), Some(next_at)) = (self.retry_connect_until, self.next_retry_at) {
            let now = Instant::now();
            if now >= until {
                self.retry_connect_until = None;
                self.next_retry_at = None;
            } else if now >= next_at {
                if !self.controller.is_searching {
                    self.trigger_search_now();
                }
                self.next_retry_at = Some(now + Duration::from_millis(600));
                ctx.request_repaint_after(Duration::from_millis(600));
            } else {
                ctx.request_repaint_after(next_at.saturating_duration_since(now));
            }
        }
    }

    fn mark_dirty_debounced(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    fn trigger_search_now(&mut self) {
        self.dirty_since = None;
        self.selected_rows.clear();
        self.checked_rows.clear();
        self.anchor_row = None;
        self.inline_path_select = None;
        self.scroll_to_row = Some(0);
        match self.query.compile() {
            Ok(search) => {
                self.controller.submit_search(search);
            }
            Err(err) => {
                self.controller.last_error = Some(err);
            }
        }
    }

    /// 写操作或外部 USN 变更后静默重建快照（保持当前滚动位置，触发后端 Catalog::cut 追平最新 USN）。
    fn refresh_current_snapshot(&mut self) {
        self.dirty_since = None;
        self.selected_rows.clear();
        self.checked_rows.clear();
        self.anchor_row = None;
        self.inline_path_select = None;
        if let Ok(search) = self.query.compile() {
            self.controller.submit_search(search);
        }
    }

    fn toggle_sort(&mut self, field: SortField) {
        if self.query.sort.field == field {
            self.query.sort.direction = match self.query.sort.direction {
                Direction::Asc => Direction::Desc,
                Direction::Desc => Direction::Asc,
            };
        } else {
            self.query.sort.field = field;
            self.query.sort.direction = Direction::Asc;
        }
        self.trigger_search_now();
    }

    fn selected_full_paths(&self) -> Vec<String> {
        self.selected_rows
            .iter()
            .filter_map(|&row_idx| self.controller.get_row(row_idx))
            .map(entry_full_path_string)
            .collect()
    }

    fn checked_entries_targets(&self) -> Vec<(String, String)> {
        self.checked_rows
            .iter()
            .filter_map(|&row_idx| self.controller.get_row(row_idx))
            .map(|e| (entry_full_path_string(e), entry_name_string(e)))
            .collect()
    }

    fn selected_total_size(&self) -> u64 {
        self.selected_rows
            .iter()
            .filter_map(|&row_idx| self.controller.get_row(row_idx))
            .filter_map(|e| e.size_bytes)
            .sum()
    }

    fn checked_total_size(&self) -> u64 {
        self.checked_rows
            .iter()
            .filter_map(|&row_idx| self.controller.get_row(row_idx))
            .filter_map(|e| e.size_bytes)
            .sum()
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.window_visible = false;
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.window_visible = true;
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.focus_search_next_frame = true;
    }

    fn handle_desktop_events(&mut self, ctx: &egui::Context) {
        for ev in self.desktop.poll_events() {
            match ev {
                DesktopEvent::ToggleWindow => {
                    if self.window_visible {
                        self.hide_window(ctx);
                    } else {
                        self.show_window(ctx);
                    }
                }
                DesktopEvent::ShowWindow => {
                    self.show_window(ctx);
                }
                DesktopEvent::QuitApp => {
                    self.force_quit = true;
                    self.controller.release_active_snapshot();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    std::process::exit(0);
                }
            }
        }

        // 拦截窗口右上角关闭按钮：默认隐藏到托盘，仅托盘“退出”或 Ctrl+Q 真正退出
        if ctx.input(|i| i.viewport().close_requested()) && !self.force_quit {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide_window(ctx);
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &egui::Context, search_id: egui::Id) {
        let search_has_focus = ctx.memory(|m| m.has_focus(search_id));
        let path_select_active = self.inline_path_select.is_some();
        let dialog_open = self.batch_rename_dialog.is_some();
        let dedup_open = self.dedup.open;
        let total = self.controller.total;

        // Ctrl+Q 彻底退出
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Q)) {
            self.force_quit = true;
            self.controller.release_active_snapshot();
            ctx.send_viewport_cmd(ViewportCommand::Close);
            std::process::exit(0);
        }

        // Esc：优先关闭重命名弹窗 / 去重窗口 / 路径划词 / 预览内查找 / 预览面板，否则隐藏窗口到托盘
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if dialog_open {
                self.batch_rename_dialog = None;
            } else if dedup_open {
                self.dedup.open = false;
            } else if path_select_active {
                self.inline_path_select = None;
            } else if self.preview.find_open {
                self.preview.close_find();
            } else if self.preview.open {
                self.preview.close();
            } else {
                self.hide_window(ctx);
            }
            return;
        }

        if dialog_open || dedup_open {
            return;
        }

        // Ctrl+F：光标或鼠标在预览面板内时，筛选范围限定为当前预览文件；否则聚焦左上角主搜索框
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::F)) {
            if self.preview.should_capture_ctrl_f(ctx) {
                self.preview.open_find();
            } else {
                self.inline_path_select = None;
                self.focus_search_next_frame = true;
            }
        }
        // Ctrl+L：始终聚焦左上角主搜索框
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::L)) {
            self.inline_path_select = None;
            self.focus_search_next_frame = true;
        }

        // 路径划词或预览查找框聚焦时，不拦截方向键/Space/Enter/Ctrl+C
        if path_select_active || self.preview.has_find_focus(ctx) {
            return;
        }

        // 上下方向键 / PageDown / PageUp 导航结果列表
        let move_delta: Option<i64> = ctx.input(|i| {
            if i.key_pressed(Key::ArrowDown) {
                Some(1)
            } else if i.key_pressed(Key::ArrowUp) {
                Some(-1)
            } else if i.key_pressed(Key::PageDown) {
                Some(20)
            } else if i.key_pressed(Key::PageUp) {
                Some(-20)
            } else {
                None
            }
        });

        if let Some(delta) = move_delta {
            if total > 0 {
                let current = self.anchor_row.unwrap_or(0) as i64;
                let next = if self.selected_rows.is_empty() {
                    0
                } else {
                    (current + delta).clamp(0, (total - 1) as i64) as u64
                };
                self.selected_rows.clear();
                self.selected_rows.insert(next);
                self.anchor_row = Some(next);
                self.scroll_to_row = Some(next as usize);
                if search_has_focus {
                    ctx.memory_mut(|m| m.surrender_focus(search_id));
                }
            }
        }

        // Space（非搜索框聚焦时）：开关右侧极速预览面板
        if !search_has_focus && ctx.input(|i| i.key_pressed(Key::Space)) {
            self.preview.toggle();
        }

        // Enter：搜索框聚焦时记录历史并立即搜索；否则打开当前选中项
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            if search_has_focus {
                let text = self.query.input.clone();
                self.persisted.push_history(&text);
                self.trigger_search_now();
            } else if let Some(first_path) = self.selected_full_paths().into_iter().next() {
                match actions::open_entry(&first_path) {
                    Ok(msg) | Err(msg) => self.set_toast(msg),
                }
            }
        }

        // Ctrl+C（非搜索框聚焦时）：若勾选复选框则批量复制文件，否则复制选中项完整路径
        if !search_has_focus && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::C)) {
            if !self.checked_rows.is_empty() {
                let paths: Vec<String> = self
                    .checked_entries_targets()
                    .into_iter()
                    .map(|(p, _)| p)
                    .collect();
                match actions::copy_files_to_clipboard(&paths) {
                    Ok(msg) | Err(msg) => self.set_toast(msg),
                }
            } else {
                let paths = self.selected_full_paths();
                match actions::copy_paths_to_clipboard(&paths) {
                    Ok(msg) | Err(msg) => self.set_toast(msg),
                }
            }
        }

        // Ctrl+Shift+O：在资源管理器中定位（仅未进入批量勾选模式时）
        if self.checked_rows.is_empty()
            && ctx.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(Key::O))
        {
            if let Some(first_path) = self.selected_full_paths().into_iter().next() {
                match actions::open_parent_dir(&first_path) {
                    Ok(msg) | Err(msg) => self.set_toast(msg),
                }
            }
        }

        // Delete（非搜索框聚焦时）：安全移至回收站（受 SAFE_READONLY_MODE 保护）
        if !search_has_focus && ctx.input(|i| i.key_pressed(Key::Delete)) {
            let paths = if !self.checked_rows.is_empty() {
                self.checked_entries_targets()
                    .into_iter()
                    .map(|(p, _)| p)
                    .collect()
            } else {
                self.selected_full_paths()
            };
            match actions::move_to_recycle_bin(&paths) {
                Ok(msg) => {
                    self.set_toast(msg);
                    self.refresh_current_snapshot();
                }
                Err(msg) => self.set_toast(msg),
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, search_id: egui::Id) {
        egui::TopBottomPanel::top("top_search_bar")
            .exact_height(34.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    // 1. 搜索输入框
                    let edit = egui::TextEdit::singleline(&mut self.query.input)
                        .id(search_id)
                        .desired_width((ui.available_width() - 590.0).max(90.0))
                        .hint_text("输入关键词即时搜索（支持 空格=AND、!取反、ext:pdf、*通配符）");
                    let resp = ui.add(edit);

                    if self.focus_search_next_frame {
                        resp.request_focus();
                        self.focus_search_next_frame = false;
                    }
                    if resp.changed() {
                        self.mark_dirty_debounced();
                    }

                    // 2. 清空按钮
                    if !self.query.input.is_empty()
                        && ui.small_button("✕").on_hover_text("清空搜索").clicked()
                    {
                        self.query.input.clear();
                        self.trigger_search_now();
                        self.focus_search_next_frame = true;
                    }

                    // 3. 搜索历史下拉
                    let history_snapshot = self.persisted.history.clone();
                    ui.menu_button("历史 v", |ui| {
                        ui.set_min_width(220.0);
                        if history_snapshot.is_empty() {
                            ui.label(RichText::new("暂无搜索历史").weak());
                        } else {
                            for item in &history_snapshot {
                                if ui.button(item).clicked() {
                                    self.query.input = item.clone();
                                    self.trigger_search_now();
                                    ui.close_menu();
                                }
                            }
                            ui.separator();
                            if ui.button("清空历史").clicked() {
                                self.persisted.history.clear();
                                self.persisted.save();
                                ui.close_menu();
                            }
                        }
                    });

                    ui.separator();

                    // 4. 内置筛选器即时切换（全部 / 图片 / 视频 / 文档 / 压缩包）
                    for f in BuiltinFilter::ALL {
                        let active = self.query.filter == f;
                        if ui.selectable_label(active, f.label()).clicked() && !active {
                            self.query.filter = f;
                            self.trigger_search_now();
                        }
                    }

                    ui.separator();

                    // 5. 匹配选项快捷切换（正则 / 大小写 / 全路径）
                    if ui
                        .selectable_label(self.query.use_regex, ".*")
                        .on_hover_text("正则表达式模式")
                        .clicked()
                    {
                        self.query.use_regex = !self.query.use_regex;
                        self.trigger_search_now();
                    }
                    if ui
                        .selectable_label(self.query.case_sensitive, "Aa")
                        .on_hover_text("区分大小写")
                        .clicked()
                    {
                        self.query.case_sensitive = !self.query.case_sensitive;
                        self.trigger_search_now();
                    }
                    if ui
                        .selectable_label(self.query.match_path, "路径")
                        .on_hover_text("匹配完整路径")
                        .clicked()
                    {
                        self.query.match_path = !self.query.match_path;
                        self.trigger_search_now();
                    }

                    ui.separator();

                    // 6. 书签下拉（加载 / 收藏当前搜索）
                    let bookmarks_snapshot = self.persisted.bookmarks.clone();
                    ui.menu_button("★ 书签", |ui| {
                        ui.set_min_width(240.0);
                        for (idx, bm) in bookmarks_snapshot.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui.button(&bm.name).clicked() {
                                    self.query.input = bm.query.clone();
                                    self.query.filter = bm.filter;
                                    self.query.use_regex = bm.use_regex;
                                    self.query.case_sensitive = bm.case_sensitive;
                                    self.query.match_path = bm.match_path;
                                    self.trigger_search_now();
                                    ui.close_menu();
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("✕").on_hover_text("删除书签").clicked() {
                                        self.persisted.remove_bookmark(idx);
                                    }
                                });
                            });
                        }
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_bookmark_name)
                                    .desired_width(140.0)
                                    .hint_text("新书签名称"),
                            );
                            if ui.button("收藏").clicked() {
                                let name = if self.new_bookmark_name.trim().is_empty() {
                                    if self.query.input.trim().is_empty() {
                                        format!("筛选: {}", self.query.filter.label())
                                    } else {
                                        self.query.input.trim().to_owned()
                                    }
                                } else {
                                    self.new_bookmark_name.trim().to_owned()
                                };
                                self.persisted.add_bookmark(Bookmark {
                                    name: name.clone(),
                                    query: self.query.input.clone(),
                                    filter: self.query.filter,
                                    use_regex: self.query.use_regex,
                                    case_sensitive: self.query.case_sensitive,
                                    match_path: self.query.match_path,
                                });
                                self.new_bookmark_name.clear();
                                self.set_toast(format!("已保存书签: {name}"));
                                ui.close_menu();
                            }
                        });
                    });

                    if ui
                        .selectable_label(self.preview.open, "预览")
                        .on_hover_text("右侧极速预览面板 (Space)")
                        .clicked()
                    {
                        self.preview.toggle();
                    }

                    if ui
                        .selectable_label(self.dedup.open, "去重")
                        .on_hover_text("扫描带括号副本并并发校验 MD5 一键清理")
                        .clicked()
                    {
                        self.dedup.toggle();
                    }

                    // 7. 系统服务管理（安装后永久免 UAC 弹窗 + .db 落盘秒开）
                    if self.auto_elevate_enabled {
                        ui.menu_button("服务", |ui| {
                            ui.set_min_width(210.0);
                            if ui
                                .button("安装系统服务（开机自启 / 免 UAC）")
                                .on_hover_text("复制到 C:\\ProgramData\\RsSearch 并注册 RsIndex 系统服务，开启 index.db 断点续传")
                                .clicked()
                            {
                                let scope = self.service_scope.clone();
                                self.run_service_action(
                                    ctx,
                                    ElevateAction::InstallScm(scope),
                                    "正在请求管理员权限安装系统服务 RsIndex...",
                                );
                                ui.close_menu();
                            }
                            if ui
                                .button("卸载系统服务")
                                .on_hover_text("停止并卸载 RsIndex 系统服务")
                                .clicked()
                            {
                                self.run_service_action(
                                    ctx,
                                    ElevateAction::UninstallScm,
                                    "正在请求管理员权限卸载系统服务 RsIndex...",
                                );
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("立即重连服务").clicked() {
                                self.trigger_search_now();
                                ui.close_menu();
                            }
                        });
                    }
                });
            });
    }

    fn render_status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom_status_bar")
            .exact_height(24.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(8, 2)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    // 左侧：命中总数 + 勾选/选中统计 + 耗时 + 后端模式
                    let total_text = format_thousands(self.controller.total);
                    ui.label(format!("{total_text} 个对象"));

                    if !self.checked_rows.is_empty() {
                        ui.separator();
                        let chk_size = format_size(self.checked_total_size());
                        ui.label(
                            RichText::new(format!(
                                "已勾选 {} 项 ({})",
                                self.checked_rows.len(),
                                chk_size
                            ))
                            .color(Color32::from_rgb(0x15, 0x65, 0xC0))
                            .strong(),
                        );
                        if ui.small_button("清空勾选").clicked() {
                            self.checked_rows.clear();
                        }
                    } else if !self.selected_rows.is_empty() {
                        ui.separator();
                        let sel_size = format_size(self.selected_total_size());
                        ui.label(format!(
                            "已选 {} 项 ({})",
                            self.selected_rows.len(),
                            sel_size
                        ));
                    }

                    if self.controller.is_searching {
                        ui.separator();
                        ui.spinner();
                        ui.label("搜索中...");
                    } else {
                        ui.separator();
                        ui.label(
                            RichText::new(format!("{} ms", self.controller.last_elapsed_ms)).weak(),
                        );
                    }

                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "{} | v{}",
                            self.controller.backend_label(),
                            SearchController::protocol_version()
                        ))
                        .weak(),
                    );

                    ui.separator();
                    let ro = actions::is_readonly_mode();
                    let (badge_text, badge_color, badge_tip) = if ro {
                        (
                            "只读保护",
                            Color32::from_rgb(0x2E, 0x7D, 0x32),
                            "当前默认只读（删除/重命名/粘贴已锁定）；点击切换为可修改模式",
                        )
                    } else {
                        (
                            "可修改模式",
                            Color32::from_rgb(0xE6, 0x51, 0x00),
                            "当前允许重命名与移至回收站；点击恢复只读保护",
                        )
                    };
                    if ui
                        .small_button(RichText::new(badge_text).color(badge_color).strong())
                        .on_hover_text(badge_tip)
                        .clicked()
                    {
                        actions::set_readonly_mode(!ro);
                        self.set_toast(if ro {
                            "已切换为可修改模式（删除仅移至回收站，重启后自动恢复只读）"
                        } else {
                            "已恢复只读保护模式"
                        });
                    }

                    // 错误或操作提示
                    let mut trigger_elevate = false;
                    if let Some(err) = &self.controller.last_error {
                        ui.separator();
                        ui.label(RichText::new(err).color(Color32::from_rgb(0xD3, 0x2F, 0x2F)));
                        if self.auto_elevate_enabled
                            && self.controller.last_error_code == Some(ErrorCode::VOLUME_UNAVAILABLE)
                            && self.elevate_rx.is_none()
                            && ui.small_button("授权启动服务").clicked()
                        {
                            trigger_elevate = true;
                        }
                    } else if let Some((msg, at)) = &self.toast_message {
                        if at.elapsed() < Duration::from_secs(4) {
                            ui.separator();
                            ui.label(RichText::new(msg).color(Color32::from_rgb(0x19, 0x76, 0xD2)));
                        }
                    }

                    if trigger_elevate {
                        self.request_elevated_service(ctx);
                    }

                    // 右侧：当前激活的正则/大小写/全路径/筛选器标签（点击即可快速关闭）
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("热键 {}", self.desktop.hotkey_label)).weak());

                        if self.query.filter != BuiltinFilter::All
                            && ui
                                .small_button(format!("筛选:{} ×", self.query.filter.label()))
                                .on_hover_text("点击关闭筛选器")
                                .clicked()
                        {
                            self.query.filter = BuiltinFilter::All;
                            self.trigger_search_now();
                        }
                        if self.query.match_path
                            && ui
                                .small_button("全路径 ×")
                                .on_hover_text("点击关闭全路径匹配")
                                .clicked()
                        {
                            self.query.match_path = false;
                            self.trigger_search_now();
                        }
                        if self.query.case_sensitive
                            && ui
                                .small_button("区分大小写 ×")
                                .on_hover_text("点击关闭区分大小写")
                                .clicked()
                        {
                            self.query.case_sensitive = false;
                            self.trigger_search_now();
                        }
                        if self.query.use_regex
                            && ui
                                .small_button("正则 ×")
                                .on_hover_text("点击关闭正则模式")
                                .clicked()
                        {
                            self.query.use_regex = false;
                            self.trigger_search_now();
                        }
                    });
                });
            });
    }

    fn render_results_table(&mut self, ctx: &egui::Context) {
        let total_rows = self.controller.total as usize;
        let current_sort = self.query.sort;
        let batch_mode = !self.checked_rows.is_empty();
        let checked_count = self.checked_rows.len();

        let mut pending_sort: Option<SortField> = None;
        let mut pending_pages_to_fetch: Vec<u64> = Vec::new();
        let mut pending_open: Option<String> = None;
        let mut pending_reveal: Option<String> = None;
        let mut pending_copy_paths: Option<Vec<String>> = None;
        let mut pending_copy_files: Option<Vec<String>> = None;
        let mut pending_paste_target: Option<String> = None;
        let mut pending_open_rename: Option<Vec<(String, String)>> = None;
        let mut pending_trash: Option<Vec<String>> = None;
        let mut pending_clear_checks = false;
        let mut pending_check_batch_50 = false;
        let mut first_visible_row: Option<u64> = None;
        let mut toggle_check_rows: Vec<(u64, bool)> = Vec::new();
        let mut clicked_row_event: Option<(u64, bool, bool)> = None;
        let mut start_inline_path: Option<(u64, String)> = None;
        let mut close_inline_path = false;

        // 预先取出当前批量勾选的目标（用于右键菜单）
        let batch_targets: Vec<(String, String)> = if batch_mode {
            self.checked_entries_targets()
        } else {
            Vec::new()
        };

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(0)))
            .show(ctx, |ui| {
                let base_color = ui.visuals().text_color();
                let weak_color = ui.visuals().weak_text_color();
                let highlight_color = if ui.visuals().dark_mode {
                    Color32::from_rgb(0xFF, 0xD5, 0x4F)
                } else {
                    Color32::from_rgb(0x0D, 0x47, 0xA1)
                };

                // 响应式列宽：左侧 26px 复选框列 + 4 列数据始终同屏可见，放大铺满且保留拖拽
                let avail_w = ui.available_width().max(360.0);
                let check_w = 26.0_f32;
                let size_w = 78.0_f32.min((avail_w * 0.14).max(52.0));
                let mod_w = 126.0_f32.min((avail_w * 0.22).max(96.0));
                let flex_w = (avail_w - check_w - size_w - mod_w - 30.0).max(120.0);
                let name_w = (flex_w * 0.40).max(60.0);
                let path_w = (flex_w - name_w).max(60.0);
                let width_bucket = (avail_w / 16.0).round() as i32;

                ui.push_id(("results_table", width_bucket), |ui| {
                    let mut builder = TableBuilder::new(ui)
                        .striped(true)
                        .resizable(true)
                        .cell_layout(Layout::left_to_right(Align::Center))
                        .column(Column::exact(check_w))
                        .column(Column::initial(name_w).at_least(56.0).clip(true))
                        .column(Column::initial(path_w).at_least(56.0).clip(true))
                        .column(Column::initial(size_w).at_least(48.0).clip(true))
                        .column(Column::initial(mod_w).at_least(84.0).clip(true))
                        .sense(Sense::click());

                    if let Some(target_row) = self.scroll_to_row.take() {
                        builder = builder.scroll_to_row(target_row, None);
                    }

                    builder
                        .header(22.0, |mut header| {
                            header.col(|ui| {
                                ui.centered_and_justified(|ui| {
                                    let label = if batch_mode { "☑" } else { "☐" };
                                    let tip = if batch_mode {
                                        "点击清空全部勾选"
                                    } else {
                                        "点击勾选当前起前 50 项（不足 50 项则全选）"
                                    };
                                    if ui
                                        .add(egui::Button::new(label).frame(false))
                                        .on_hover_text(tip)
                                        .clicked()
                                    {
                                        if batch_mode {
                                            pending_clear_checks = true;
                                        } else {
                                            pending_check_batch_50 = true;
                                        }
                                    }
                                });
                            });
                            header.col(|ui| {
                                if sort_header_button(ui, "名称", SortField::Name, current_sort) {
                                    pending_sort = Some(SortField::Name);
                                }
                            });
                            header.col(|ui| {
                                if sort_header_button(ui, "路径", SortField::FullPath, current_sort)
                                {
                                    pending_sort = Some(SortField::FullPath);
                                }
                            });
                            header.col(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if sort_header_button(
                                        ui,
                                        "大小",
                                        SortField::Size,
                                        current_sort,
                                    ) {
                                        pending_sort = Some(SortField::Size);
                                    }
                                });
                            });
                            header.col(|ui| {
                                if sort_header_button(
                                    ui,
                                    "修改时间",
                                    SortField::Modified,
                                    current_sort,
                                ) {
                                    pending_sort = Some(SortField::Modified);
                                }
                            });
                        })
                        .body(|body| {
                            // 百万级虚拟滚动核心：仅遍历当前视口内可见的几十行
                            body.rows(ROW_HEIGHT, total_rows, |mut row| {
                                let row_idx = row.index() as u64;
                                if first_visible_row.is_none() {
                                    first_visible_row = Some(row_idx);
                                }
                                let is_checked = self.checked_rows.contains(&row_idx);
                                // 互斥高亮：批量模式下仅复选框勾选行变蓝，单选模式下仅单选行变蓝，杜绝歧义
                                let is_selected = if batch_mode {
                                    is_checked
                                } else {
                                    self.selected_rows.contains(&row_idx)
                                };
                                row.set_selected(is_selected);

                                let page_idx = row_idx / (PAGE_SIZE as u64);
                                let entry = self.controller.get_row(row_idx);

                                if entry.is_none() {
                                    pending_pages_to_fetch.push(page_idx);
                                    pending_pages_to_fetch.push(page_idx + 1);
                                }

                                // 列 0：最左侧复选框
                                row.col(|ui| {
                                    ui.centered_and_justified(|ui| {
                                        let mut checked = is_checked;
                                        if ui.checkbox(&mut checked, "").changed() {
                                            toggle_check_rows.push((row_idx, checked));
                                        }
                                    });
                                });

                                let row_entry_info =
                                    entry.map(|e| (entry_full_path_string(e), entry_name_string(e)));
                                let mut row_action = RowMenuAction::None;

                                // 列 1：独立矢量图标 + 名称（截断时仅显示 egui 原生单次完整 Tooltip）
                                row.col(|ui| {
                                    if let Some(e) = entry {
                                        draw_entry_icon(ui, e);
                                        let mut job = build_name_layout_job(
                                            e,
                                            base_color,
                                            highlight_color,
                                        );
                                        job.wrap = egui::text::TextWrapping {
                                            max_width: (ui.available_width() - 4.0).max(16.0),
                                            max_rows: 1,
                                            break_anywhere: true,
                                            overflow_character: Some('…'),
                                        };
                                        let name_resp = ui.add(
                                            egui::Label::new(job)
                                                .selectable(false)
                                                .sense(Sense::click()),
                                        );
                                        let cell_resp = ui.interact(
                                            ui.max_rect(),
                                            ui.id().with(("name_cell", row_idx)),
                                            Sense::click(),
                                        );
                                        if name_resp.double_clicked() || cell_resp.double_clicked()
                                        {
                                            pending_open = Some(entry_full_path_string(e));
                                        } else if name_resp.clicked() || cell_resp.clicked() {
                                            let (ctrl, shift) = ctx
                                                .input(|i| (i.modifiers.ctrl, i.modifiers.shift));
                                            clicked_row_event = Some((row_idx, ctrl, shift));
                                        }
                                        if let Some((ref full, ref name)) = row_entry_info {
                                            let act = &mut row_action;
                                            name_resp.context_menu(|ui| {
                                                show_row_context_menu(
                                                    ui,
                                                    batch_mode,
                                                    checked_count,
                                                    &batch_targets,
                                                    full,
                                                    name,
                                                    act,
                                                );
                                            });
                                            cell_resp.context_menu(|ui| {
                                                show_row_context_menu(
                                                    ui,
                                                    batch_mode,
                                                    checked_count,
                                                    &batch_targets,
                                                    full,
                                                    name,
                                                    act,
                                                );
                                            });
                                        }
                                    } else {
                                        ui.label(RichText::new("加载中...").weak());
                                    }
                                });

                                // 列 2：路径列（双击变为带光标的可局部划词框，任何修改自动回滚，仅用于选取复制）
                                row.col(|ui| {
                                    if let Some(e) = entry {
                                        let is_editing_this_path = self
                                            .inline_path_select
                                            .as_ref()
                                            .is_some_and(|st| st.row_idx == row_idx);

                                        if is_editing_this_path {
                                            if let Some(st) = self.inline_path_select.as_mut() {
                                                let te_id =
                                                    egui::Id::new(("inline_path_te", row_idx));
                                                let te_resp = ui.add(
                                                    egui::TextEdit::singleline(&mut st.buffer)
                                                        .id(te_id)
                                                        .desired_width(ui.available_width())
                                                        .font(FontId::proportional(12.5))
                                                        .frame(true),
                                                );
                                                // 严格禁止编辑修改：任何输入/退格/粘贴立即回滚，但完整保留光标与局部划词选取
                                                if te_resp.changed() {
                                                    st.buffer.clone_from(&st.original);
                                                }
                                                if st.just_opened {
                                                    te_resp.request_focus();
                                                    st.just_opened = false;
                                                } else if te_resp.lost_focus() {
                                                    close_inline_path = true;
                                                }
                                            }
                                        } else {
                                            let mut job = build_dir_layout_job(
                                                e,
                                                weak_color,
                                                highlight_color,
                                            );
                                            job.wrap = egui::text::TextWrapping {
                                                max_width: (ui.available_width() - 4.0).max(16.0),
                                                max_rows: 1,
                                                break_anywhere: true,
                                                overflow_character: Some('…'),
                                            };
                                            let dir_resp = ui.add(
                                                egui::Label::new(job)
                                                    .selectable(false)
                                                    .sense(Sense::click()),
                                            );
                                            let cell_resp = ui.interact(
                                                ui.max_rect(),
                                                ui.id().with(("path_cell", row_idx)),
                                                Sense::click(),
                                            );
                                            if dir_resp.double_clicked()
                                                || cell_resp.double_clicked()
                                            {
                                                start_inline_path =
                                                    Some((row_idx, entry_dir_string(e)));
                                            } else if dir_resp.clicked() || cell_resp.clicked() {
                                                let (ctrl, shift) = ctx.input(|i| {
                                                    (i.modifiers.ctrl, i.modifiers.shift)
                                                });
                                                clicked_row_event = Some((row_idx, ctrl, shift));
                                            }
                                            if let Some((ref full, ref name)) = row_entry_info {
                                                let act = &mut row_action;
                                                dir_resp.context_menu(|ui| {
                                                    show_row_context_menu(
                                                        ui,
                                                        batch_mode,
                                                        checked_count,
                                                        &batch_targets,
                                                        full,
                                                        name,
                                                        act,
                                                    );
                                                });
                                                cell_resp.context_menu(|ui| {
                                                    show_row_context_menu(
                                                        ui,
                                                        batch_mode,
                                                        checked_count,
                                                        &batch_targets,
                                                        full,
                                                        name,
                                                        act,
                                                    );
                                                });
                                            }
                                        }
                                    }
                                });

                                // 列 3：大小（文件夹同步显示聚合递归大小，整格支持右键菜单）
                                row.col(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if let Some(e) = entry {
                                            if let Some(sz) = e.size_bytes {
                                                let txt = RichText::new(format_size(sz)).monospace();
                                                let txt = if e.kind == EntryKind::Directory {
                                                    txt.color(Color32::from_rgb(0xB2, 0x6A, 0x00))
                                                } else {
                                                    txt
                                                };
                                                ui.add(egui::Label::new(txt).selectable(false));
                                            }
                                        }
                                    });
                                    let cell_resp = ui.interact(
                                        ui.max_rect(),
                                        ui.id().with(("size_cell", row_idx)),
                                        Sense::click(),
                                    );
                                    if cell_resp.clicked() {
                                        let (ctrl, shift) =
                                            ctx.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
                                        clicked_row_event = Some((row_idx, ctrl, shift));
                                    }
                                    if let Some((ref full, ref name)) = row_entry_info {
                                        let act = &mut row_action;
                                        cell_resp.context_menu(|ui| {
                                            show_row_context_menu(
                                                ui,
                                                batch_mode,
                                                checked_count,
                                                &batch_targets,
                                                full,
                                                name,
                                                act,
                                            );
                                        });
                                    }
                                });

                                // 列 4：修改时间（整格支持右键菜单）
                                row.col(|ui| {
                                    if let Some(e) = entry {
                                        if let Some(ft) = e.modified_utc {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(format_filetime(ft)).monospace(),
                                                )
                                                .selectable(false),
                                            );
                                        }
                                    }
                                    let cell_resp = ui.interact(
                                        ui.max_rect(),
                                        ui.id().with(("mod_cell", row_idx)),
                                        Sense::click(),
                                    );
                                    if cell_resp.clicked() {
                                        let (ctrl, shift) =
                                            ctx.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
                                        clicked_row_event = Some((row_idx, ctrl, shift));
                                    }
                                    if let Some((ref full, ref name)) = row_entry_info {
                                        let act = &mut row_action;
                                        cell_resp.context_menu(|ui| {
                                            show_row_context_menu(
                                                ui,
                                                batch_mode,
                                                checked_count,
                                                &batch_targets,
                                                full,
                                                name,
                                                act,
                                            );
                                        });
                                    }
                                });

                                let resp = row.response();
                                if resp.clicked() {
                                    let (ctrl, shift) =
                                        ctx.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
                                    clicked_row_event = Some((row_idx, ctrl, shift));
                                }
                                if let Some((ref full, ref name)) = row_entry_info {
                                    let act = &mut row_action;
                                    resp.context_menu(|ui| {
                                        show_row_context_menu(
                                            ui,
                                            batch_mode,
                                            checked_count,
                                            &batch_targets,
                                            full,
                                            name,
                                            act,
                                        );
                                    });
                                }

                                match row_action {
                                    RowMenuAction::None => {}
                                    RowMenuAction::Open(p) => pending_open = Some(p),
                                    RowMenuAction::Reveal(p) => pending_reveal = Some(p),
                                    RowMenuAction::CopyPaths(ps) => pending_copy_paths = Some(ps),
                                    RowMenuAction::CopyFiles(ps) => pending_copy_files = Some(ps),
                                    RowMenuAction::Paste(p) => pending_paste_target = Some(p),
                                    RowMenuAction::OpenRename(ts) => pending_open_rename = Some(ts),
                                    RowMenuAction::Trash(ps) => pending_trash = Some(ps),
                                    RowMenuAction::ClearChecks => pending_clear_checks = true,
                                }
                            });
                        });
                });
            });

        // 更新路径划词状态
        if close_inline_path {
            self.inline_path_select = None;
        }
        if let Some((row_idx, dir_text)) = start_inline_path {
            self.inline_path_select = Some(InlinePathSelect {
                row_idx,
                original: dir_text.clone(),
                buffer: dir_text,
                just_opened: true,
            });
        }

        // 应用本帧收集的状态变更
        pending_pages_to_fetch.sort_unstable();
        pending_pages_to_fetch.dedup();
        for p in pending_pages_to_fetch {
            self.controller.ensure_page(p);
        }

        if pending_clear_checks {
            self.checked_rows.clear();
        }
        if pending_check_batch_50 && self.controller.total > 0 {
            let start = first_visible_row
                .unwrap_or(0)
                .min(self.controller.total.saturating_sub(1));
            let end = start.saturating_add(50).min(self.controller.total);
            self.checked_rows.clear();
            self.selected_rows.clear();
            self.anchor_row = None;
            for idx in start..end {
                self.checked_rows.insert(idx);
                self.controller.ensure_page(idx / (PAGE_SIZE as u64));
            }
            self.set_toast(format!("已勾选 {} 项（单次上限 50 项）", end - start));
        }
        for (row_idx, checked) in toggle_check_rows {
            if checked {
                self.checked_rows.insert(row_idx);
                // 进入批量模式时清空此前单选高亮，避免出现“未勾选却变蓝”的歧义行
                self.selected_rows.clear();
                self.anchor_row = None;
            } else {
                self.checked_rows.remove(&row_idx);
            }
        }

        if let Some(field) = pending_sort {
            self.toggle_sort(field);
        }

        if let Some((row_idx, ctrl, shift)) = clicked_row_event {
            if self
                .inline_path_select
                .as_ref()
                .is_some_and(|st| st.row_idx != row_idx)
            {
                self.inline_path_select = None;
            }
            // 批量勾选模式下点击行文字（非复选框）：退出批量模式并单选该行
            if !self.checked_rows.is_empty() {
                self.checked_rows.clear();
                self.selected_rows.clear();
                self.selected_rows.insert(row_idx);
                self.anchor_row = Some(row_idx);
            } else if shift {
                if let Some(anchor) = self.anchor_row {
                    let (lo, hi) = if anchor <= row_idx {
                        (anchor, row_idx)
                    } else {
                        (row_idx, anchor)
                    };
                    self.selected_rows.clear();
                    let capped_hi = hi.min(lo.saturating_add(5000));
                    for idx in lo..=capped_hi {
                        self.selected_rows.insert(idx);
                    }
                } else {
                    self.selected_rows.insert(row_idx);
                    self.anchor_row = Some(row_idx);
                }
            } else if ctrl {
                if !self.selected_rows.remove(&row_idx) {
                    self.selected_rows.insert(row_idx);
                }
                self.anchor_row = Some(row_idx);
            } else {
                self.selected_rows.clear();
                self.selected_rows.insert(row_idx);
                self.anchor_row = Some(row_idx);
            }
        }

        if let Some(path) = pending_open {
            match actions::open_entry(&path) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(path) = pending_reveal {
            match actions::open_parent_dir(&path) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(paths) = pending_copy_paths {
            match actions::copy_paths_to_clipboard(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(paths) = pending_copy_files {
            match actions::copy_files_to_clipboard(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(target) = pending_paste_target {
            match actions::paste_into_target(&target) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(targets) = pending_open_rename {
            let single_name = if targets.len() == 1 {
                targets[0].1.clone()
            } else {
                String::new()
            };
            self.batch_rename_dialog = Some(BatchRenameDialog {
                targets,
                find: String::new(),
                replace: String::new(),
                prefix: String::new(),
                suffix: String::new(),
                add_index: false,
                single_name,
                just_opened: true,
            });
        }
        if let Some(paths) = pending_trash {
            match actions::move_to_recycle_bin(&paths) {
                Ok(msg) => {
                    self.set_toast(msg);
                    self.refresh_current_snapshot();
                }
                Err(msg) => self.set_toast(msg),
            }
        }
    }

    fn render_batch_rename_dialog(&mut self, ctx: &egui::Context) {
        let mut close_dialog = false;
        let mut execute_plans: Option<Vec<(String, String)>> = None;

        if let Some(dlg) = &mut self.batch_rename_dialog {
            let title = if dlg.targets.len() == 1 {
                "重命名".to_owned()
            } else {
                format!("批量重命名 ({} 项)", dlg.targets.len())
            };

            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(480.0)
                .show(ctx, |ui| {
                    if dlg.targets.len() == 1 {
                        ui.label(RichText::new(format!("原路径：{}", dlg.targets[0].0)).weak());
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("新名称：");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut dlg.single_name)
                                    .desired_width(360.0),
                            );
                            if dlg.just_opened {
                                resp.request_focus();
                                dlg.just_opened = false;
                            }
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                execute_plans = Some(dlg.build_plans());
                                close_dialog = true;
                            }
                        });
                    } else {
                        dlg.just_opened = false;
                        egui::Grid::new("batch_rename_grid")
                            .num_columns(2)
                            .spacing([8.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("查找文本：");
                                ui.add(
                                    egui::TextEdit::singleline(&mut dlg.find).desired_width(340.0),
                                );
                                ui.end_row();

                                ui.label("替换为：");
                                ui.add(
                                    egui::TextEdit::singleline(&mut dlg.replace)
                                        .desired_width(340.0),
                                );
                                ui.end_row();

                                ui.label("添加前缀：");
                                ui.add(
                                    egui::TextEdit::singleline(&mut dlg.prefix)
                                        .desired_width(340.0),
                                );
                                ui.end_row();

                                ui.label("添加后缀：");
                                ui.add(
                                    egui::TextEdit::singleline(&mut dlg.suffix)
                                        .desired_width(340.0),
                                );
                                ui.end_row();

                                ui.label("序号：");
                                ui.checkbox(&mut dlg.add_index, "追加递增序号 (_001, _002...)");
                                ui.end_row();
                            });

                        ui.separator();
                        ui.label(RichText::new("重命名预览（最多显示前 8 项）：").strong());
                        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                            for (i, (_, orig_name)) in dlg.targets.iter().take(8).enumerate() {
                                let next_name = dlg.preview_name(orig_name, i);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(orig_name).weak());
                                    ui.label("→");
                                    ui.label(RichText::new(next_name).strong());
                                });
                            }
                            if dlg.targets.len() > 8 {
                                ui.label(
                                    RichText::new(format!(
                                        "... 其余 {} 项省略",
                                        dlg.targets.len() - 8
                                    ))
                                    .weak(),
                                );
                            }
                        });
                    }

                    if actions::is_readonly_mode() {
                        ui.separator();
                        ui.label(
                            RichText::new(
                                "提示：当前处于 SAFE_READONLY_MODE 只读保护，点击确认不会修改真实磁盘文件。",
                            )
                            .color(Color32::from_rgb(0x2E, 0x7D, 0x32)),
                        );
                    }

                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("取消").clicked() {
                                close_dialog = true;
                            }
                            if ui.button("确认重命名").clicked() {
                                execute_plans = Some(dlg.build_plans());
                                close_dialog = true;
                            }
                        });
                    });
                });
        }

        if close_dialog {
            self.batch_rename_dialog = None;
        }
        if let Some(plans) = execute_plans {
            match actions::batch_rename(&plans) {
                Ok(msg) => {
                    self.set_toast(msg);
                    self.refresh_current_snapshot();
                }
                Err(msg) => self.set_toast(msg),
            }
        }
    }
}

impl eframe::App for RsSearchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. 处理托盘与全局热键事件
        self.handle_desktop_events(ctx);

        // 2. 排空后台搜索/分页事件；若后端快照过期则透明自动重建
        if self.controller.poll_events() {
            self.trigger_search_now();
        }
        self.poll_service_lifecycle(ctx);

        // 3. 防抖触发即时搜索
        if let Some(since) = self.dirty_since {
            let elapsed = since.elapsed();
            if elapsed >= Duration::from_millis(DEBOUNCE_MS) {
                self.trigger_search_now();
            } else {
                ctx.request_repaint_after(Duration::from_millis(DEBOUNCE_MS) - elapsed);
            }
        }

        let search_id = egui::Id::new("rs_search_input_box");

        // 4. 键盘快捷键
        self.handle_global_shortcuts(ctx, search_id);

        // 5. 同步当前选中项给右侧极速预览面板（SidePanel 必须在 CentralPanel 前渲染）
        let preview_target = self
            .anchor_row
            .or_else(|| self.selected_rows.iter().next().copied())
            .and_then(|idx| self.controller.get_row(idx))
            .map(|e| (entry_full_path_string(e), e.kind, e.size_bytes));
        self.preview.sync_selection(preview_target, ctx);

        // 6. 渲染紧凑布局：顶搜索栏 + 底状态栏 + 右侧预览面板 + 中间百万行虚拟表格 + 弹窗
        self.render_top_bar(ctx, search_id);
        self.render_status_bar(ctx);
        if let Some(msg) = self.preview.render(ctx) {
            self.set_toast(msg);
        }
        self.render_results_table(ctx);
        self.render_batch_rename_dialog(ctx);
        if let Some((msg, need_refresh)) = self.dedup.render(ctx, &self.controller.client_arc()) {
            self.set_toast(msg);
            if need_refresh {
                self.refresh_current_snapshot();
            }
        }
    }
}

enum RowMenuAction {
    None,
    Open(String),
    Reveal(String),
    CopyPaths(Vec<String>),
    CopyFiles(Vec<String>),
    Paste(String),
    OpenRename(Vec<(String, String)>),
    Trash(Vec<String>),
    ClearChecks,
}

fn show_row_context_menu(
    ui: &mut egui::Ui,
    batch_mode: bool,
    checked_count: usize,
    batch_targets: &[(String, String)],
    full: &str,
    name: &str,
    action: &mut RowMenuAction,
) {
    if batch_mode {
        ui.label(RichText::new(format!("批量模式：已勾选 {checked_count} 项")).strong());
        ui.separator();

        if ui
            .button(format!("批量复制 ({checked_count} 项)"))
            .clicked()
        {
            *action = RowMenuAction::CopyFiles(batch_targets.iter().map(|(p, _)| p.clone()).collect());
            ui.close_menu();
        }
        if ui
            .button(format!("批量重命名 ({checked_count} 项)..."))
            .clicked()
        {
            *action = RowMenuAction::OpenRename(batch_targets.to_vec());
            ui.close_menu();
        }
        let del_label = if actions::is_readonly_mode() {
            format!("批量移至回收站 ({checked_count} 项，只读锁定)")
        } else {
            format!("批量移至回收站 ({checked_count} 项)")
        };
        if ui.button(del_label).clicked() {
            *action = RowMenuAction::Trash(batch_targets.iter().map(|(p, _)| p.clone()).collect());
            ui.close_menu();
        }

        ui.separator();
        ui.add_enabled(false, egui::Button::new("打开 (Enter)"));
        ui.add_enabled(
            false,
            egui::Button::new("用资源管理器打开 (Ctrl+Shift+O)"),
        );
        ui.add_enabled(false, egui::Button::new("复制完整路径 (Ctrl+C)"));
        ui.add_enabled(false, egui::Button::new("粘贴到此处"));

        ui.separator();
        if ui.button("清空勾选").clicked() {
            *action = RowMenuAction::ClearChecks;
            ui.close_menu();
        }
    } else {
        if ui.button("打开 (Enter)").clicked() {
            *action = RowMenuAction::Open(full.to_owned());
            ui.close_menu();
        }
        if ui.button("用资源管理器打开 (Ctrl+Shift+O)").clicked() {
            *action = RowMenuAction::Reveal(full.to_owned());
            ui.close_menu();
        }
        if ui.button("复制完整路径 (Ctrl+C)").clicked() {
            *action = RowMenuAction::CopyPaths(vec![full.to_owned()]);
            ui.close_menu();
        }
        ui.separator();
        if ui.button("复制文件").clicked() {
            *action = RowMenuAction::CopyFiles(vec![full.to_owned()]);
            ui.close_menu();
        }
        if ui.button("重命名...").clicked() {
            *action = RowMenuAction::OpenRename(vec![(full.to_owned(), name.to_owned())]);
            ui.close_menu();
        }
        let paste_label = if actions::is_readonly_mode() {
            "粘贴到此处 (只读锁定)"
        } else {
            "粘贴到此处"
        };
        if ui.button(paste_label).clicked() {
            *action = RowMenuAction::Paste(full.to_owned());
            ui.close_menu();
        }
        ui.separator();
        let del_label = if actions::is_readonly_mode() {
            "移至回收站 (已由只读模式锁定)"
        } else {
            "移至回收站 (Delete)"
        };
        if ui.button(del_label).clicked() {
            *action = RowMenuAction::Trash(vec![full.to_owned()]);
            ui.close_menu();
        }
    }
}

/// 纯矢量绘制高清 14x14 文件/文件夹图标（零外部图片依赖，清晰区分文件夹与文件）。
fn draw_entry_icon(ui: &mut egui::Ui, entry: &FileEntry) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(15.0, 14.0), Sense::hover());
    let painter = ui.painter();

    if entry.kind == EntryKind::Directory {
        // 经典琥珀黄文件夹图标（顶部折耳 + 主体矩形）
        let tab = Rect::from_min_max(
            Pos2::new(rect.left() + 1.0, rect.top() + 2.0),
            Pos2::new(rect.left() + 7.0, rect.top() + 5.0),
        );
        let body = Rect::from_min_max(
            Pos2::new(rect.left() + 1.0, rect.top() + 4.0),
            Pos2::new(rect.right() - 1.0, rect.bottom() - 1.5),
        );
        let fill = Color32::from_rgb(0xF6, 0xC3, 0x43);
        let border = Color32::from_rgb(0xC8, 0x8A, 0x04);
        painter.rect_filled(tab, CornerRadius::same(1), border);
        painter.rect_filled(body, CornerRadius::same(1), fill);
        painter.rect_stroke(
            body,
            CornerRadius::same(1),
            Stroke::new(1.0_f32, border),
            StrokeKind::Inside,
        );
    } else {
        // 清爽文档纸张图标 + 底部色条按扩展名区分类型
        let page = Rect::from_min_max(
            Pos2::new(rect.left() + 2.5, rect.top() + 1.0),
            Pos2::new(rect.right() - 2.5, rect.bottom() - 1.0),
        );
        let fill = if ui.visuals().dark_mode {
            Color32::from_rgb(0x3B, 0x42, 0x52)
        } else {
            Color32::from_rgb(0xFA, 0xFA, 0xFC)
        };
        let border = Color32::from_rgb(0x88, 0x94, 0xA6);
        painter.rect_filled(page, CornerRadius::same(1), fill);
        painter.rect_stroke(
            page,
            CornerRadius::same(1),
            Stroke::new(1.0_f32, border),
            StrokeKind::Inside,
        );

        let accent = file_accent_color(entry);
        let strip = Rect::from_min_max(
            Pos2::new(page.left() + 2.0, page.bottom() - 4.0),
            Pos2::new(page.right() - 2.0, page.bottom() - 2.0),
        );
        painter.rect_filled(strip, CornerRadius::same(0), accent);
    }
}

fn file_accent_color(entry: &FileEntry) -> Color32 {
    let name = entry_name_string(entry);
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" => {
            Color32::from_rgb(0x2E, 0x9E, 0x5B)
        }
        "mp4" | "mkv" | "mov" | "avi" | "webm" => Color32::from_rgb(0x8E, 0x44, 0xAD),
        "zip" | "7z" | "rar" | "tar" | "gz" => Color32::from_rgb(0xE6, 0x7E, 0x22),
        "rs" | "toml" | "json" | "md" => Color32::from_rgb(0x29, 0x80, 0xB9),
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" => {
            Color32::from_rgb(0xC0, 0x39, 0x2B)
        }
        _ => Color32::from_rgb(0x7F, 0x8C, 0x8D),
    }
}

fn sort_header_button(ui: &mut egui::Ui, label: &str, field: SortField, current: Sort) -> bool {
    let text = if current.field == field {
        match current.direction {
            Direction::Asc => format!("{label} ▲"),
            Direction::Desc => format!("{label} ▼"),
        }
    } else {
        label.to_owned()
    };
    ui.add(egui::Button::new(RichText::new(text).strong()).frame(false))
        .clicked()
}

fn entry_full_path_string(entry: &FileEntry) -> String {
    String::from_utf16_lossy(&entry.full_path)
}

fn entry_name_string(entry: &FileEntry) -> String {
    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    String::from_utf16_lossy(&entry.full_path[name_start..])
}

fn entry_dir_string(entry: &FileEntry) -> String {
    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    let dir_end = if name_start > 3 && entry.full_path.get(name_start - 1) == Some(&(b'\\' as u16)) {
        name_start - 1
    } else {
        name_start
    };
    String::from_utf16_lossy(&entry.full_path[..dir_end])
}

/// 基于 rs_protocol::Highlight（UTF-16 半开区间）渲染带加粗高亮的文件名。
fn build_name_layout_job(
    entry: &FileEntry,
    normal_color: Color32,
    hl_color: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = if entry.kind == EntryKind::Directory {
        TextFormat::simple(
            FontId::new(13.0, egui::FontFamily::Name("bold".into())),
            normal_color,
        )
    } else {
        TextFormat::simple(FontId::proportional(13.0), normal_color)
    };
    let bold_fmt = TextFormat {
        font_id: FontId::new(13.0, egui::FontFamily::Name("bold".into())),
        color: hl_color,
        background: Color32::from_rgba_unmultiplied(
            hl_color.r(),
            hl_color.g(),
            hl_color.b(),
            28,
        ),
        ..Default::default()
    };

    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    let name_u16 = &entry.full_path[name_start..];
    let spans = collect_merged_spans(&entry.highlights, name_u16.len(), |h| match h.field {
        TextField::Name => Some((h.start_u16 as usize, h.end_u16 as usize)),
        TextField::FullPath => {
            let s = h.start_u16 as usize;
            let e = h.end_u16 as usize;
            if e <= name_start {
                None
            } else {
                Some((s.saturating_sub(name_start), e.saturating_sub(name_start)))
            }
        }
    });

    append_utf16_with_spans(&mut job, name_u16, &spans, &normal_fmt, &bold_fmt);
    job
}

/// 基于 rs_protocol::Highlight 渲染父目录路径（全路径匹配时同步高亮）。
fn build_dir_layout_job(
    entry: &FileEntry,
    normal_color: Color32,
    hl_color: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = TextFormat::simple(FontId::proportional(12.5), normal_color);
    let bold_fmt = TextFormat {
        font_id: FontId::new(12.5, egui::FontFamily::Name("bold".into())),
        color: hl_color,
        background: Color32::from_rgba_unmultiplied(
            hl_color.r(),
            hl_color.g(),
            hl_color.b(),
            24,
        ),
        ..Default::default()
    };

    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    // 去掉末尾分隔符（保留盘符根目录如 C:\）
    let dir_end = if name_start > 3 && entry.full_path.get(name_start - 1) == Some(&(b'\\' as u16)) {
        name_start - 1
    } else {
        name_start
    };
    let dir_u16 = &entry.full_path[..dir_end];
    let spans = collect_merged_spans(&entry.highlights, dir_u16.len(), |h| match h.field {
        TextField::FullPath => {
            let s = h.start_u16 as usize;
            let e = h.end_u16 as usize;
            if s >= dir_end {
                None
            } else {
                Some((s, e.min(dir_end)))
            }
        }
        TextField::Name => None,
    });

    append_utf16_with_spans(&mut job, dir_u16, &spans, &normal_fmt, &bold_fmt);
    job
}

fn collect_merged_spans(
    highlights: &[Highlight],
    len: usize,
    map_fn: impl Fn(&Highlight) -> Option<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut raw: Vec<(usize, usize)> = highlights
        .iter()
        .filter_map(map_fn)
        .map(|(s, e)| (s.min(len), e.min(len)))
        .filter(|(s, e)| s < e)
        .collect();
    raw.sort_unstable_by_key(|&(s, _)| s);

    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
    for (s, e) in raw {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

fn append_utf16_with_spans(
    job: &mut LayoutJob,
    u16_slice: &[u16],
    spans: &[(usize, usize)],
    normal_fmt: &TextFormat,
    bold_fmt: &TextFormat,
) {
    let mut cursor = 0usize;
    for &(s, e) in spans {
        if cursor < s {
            let text = String::from_utf16_lossy(&u16_slice[cursor..s]);
            job.append(&text, 0.0, normal_fmt.clone());
        }
        let hl_text = String::from_utf16_lossy(&u16_slice[s..e]);
        job.append(&hl_text, 0.0, bold_fmt.clone());
        cursor = e;
    }
    if cursor < u16_slice.len() {
        let tail = String::from_utf16_lossy(&u16_slice[cursor..]);
        job.append(&tail, 0.0, normal_fmt.clone());
    }
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_filetime(ft: i64) -> String {
    let unix_secs = ft / 10_000_000 - WINDOWS_EPOCH_DIFF_SECS;
    chrono::DateTime::from_timestamp(unix_secs, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "-".to_owned())
}

fn format_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}