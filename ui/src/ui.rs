//! Everything 风格极简高密度 GUI 主界面：
//! - 单行紧凑顶部搜索栏（防抖即时搜索、历史下拉、内置筛选切换、书签、正则/大小写/全路径开关）
//! - 百万行 60 FPS 虚拟滚动表格（按快照分页拉取、可拖拽列宽、点击列头排序、UTF-16 关键词加粗高亮）
//! - 极窄底部状态栏（命中总数、选中项数与大小、可点击关闭的激活筛选标签、安全只读状态）

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::text::LayoutJob;
use egui::{Align, Color32, FontId, Key, Layout, RichText, Sense, TextFormat, ViewportCommand};
use egui_extras::{Column, TableBuilder};
use rs_protocol::{Direction, EntryKind, FileEntry, Highlight, Sort, SortField, TextField};

use crate::actions::{self, SAFE_READONLY_MODE};
use crate::client::{SearchClient, SearchController, PAGE_SIZE};
use crate::desktop::{DesktopEvent, DesktopIntegration};
use crate::query::{BuiltinFilter, QueryState};
use crate::storage::{Bookmark, PersistedState};

const DEBOUNCE_MS: u64 = 90;
const ROW_HEIGHT: f32 = 20.0;
const WINDOWS_EPOCH_DIFF_SECS: i64 = 11_644_473_600;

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
    anchor_row: Option<u64>,
    scroll_to_row: Option<usize>,

    toast_message: Option<(String, Instant)>,
    new_bookmark_name: String,
}

impl RsSearchApp {
    pub fn new(cc: &eframe::CreationContext<'_>, client: Arc<dyn SearchClient>) -> Self {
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
            anchor_row: None,
            scroll_to_row: None,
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

    fn mark_dirty_debounced(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    fn trigger_search_now(&mut self) {
        self.dirty_since = None;
        self.selected_rows.clear();
        self.anchor_row = None;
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

    fn selected_total_size(&self) -> u64 {
        self.selected_rows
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
        let total = self.controller.total;

        // Ctrl+Q 彻底退出
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Q)) {
            self.force_quit = true;
            self.controller.release_active_snapshot();
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        // Ctrl+F / Ctrl+L 聚焦搜索框
        if ctx.input(|i| i.modifiers.ctrl && (i.key_pressed(Key::F) || i.key_pressed(Key::L))) {
            self.focus_search_next_frame = true;
        }

        // Esc：隐藏到系统托盘（Everything 经典行为）
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.hide_window(ctx);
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
                // 方向键切入列表时，释放搜索框焦点以便回车直接打开文件
                if search_has_focus {
                    ctx.memory_mut(|m| m.surrender_focus(search_id));
                }
            }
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

        // Ctrl+C（非搜索框聚焦时）：复制选中项完整路径
        if !search_has_focus && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::C)) {
            let paths = self.selected_full_paths();
            match actions::copy_paths_to_clipboard(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }

        // Ctrl+Shift+O：在资源管理器中定位
        if ctx.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(Key::O)) {
            if let Some(first_path) = self.selected_full_paths().into_iter().next() {
                match actions::open_parent_dir(&first_path) {
                    Ok(msg) | Err(msg) => self.set_toast(msg),
                }
            }
        }

        // Delete（非搜索框聚焦时）：安全移至回收站（受 SAFE_READONLY_MODE 保护）
        if !search_has_focus && ctx.input(|i| i.key_pressed(Key::Delete)) {
            let paths = self.selected_full_paths();
            match actions::move_to_recycle_bin(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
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
                        .desired_width((ui.available_width() - 470.0).max(200.0))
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
                    if !self.query.input.is_empty() && ui.small_button("✕").on_hover_text("清空搜索").clicked() {
                        self.query.input.clear();
                        self.trigger_search_now();
                        self.focus_search_next_frame = true;
                    }

                    // 3. 搜索历史下拉
                    let history_snapshot = self.persisted.history.clone();
                    ui.menu_button("▾ 历史", |ui| {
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
                    // 左侧：命中总数 + 选中项数/大小 + 耗时 + 后端模式
                    let total_text = format_thousands(self.controller.total);
                    ui.label(format!("{total_text} 个对象"));

                    if !self.selected_rows.is_empty() {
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

                    if SAFE_READONLY_MODE {
                        ui.separator();
                        ui.label(
                            RichText::new("只读保护")
                                .color(Color32::from_rgb(0x2E, 0x7D, 0x32))
                                .strong(),
                        )
                        .on_hover_text("SAFE_READONLY_MODE=true：删除操作已被硬性拦截");
                    }

                    // 错误或操作提示
                    if let Some(err) = &self.controller.last_error {
                        ui.separator();
                        ui.label(RichText::new(err).color(Color32::from_rgb(0xD3, 0x2F, 0x2F)));
                    } else if let Some((msg, at)) = &self.toast_message {
                        if at.elapsed() < Duration::from_secs(4) {
                            ui.separator();
                            ui.label(RichText::new(msg).color(Color32::from_rgb(0x19, 0x76, 0xD2)));
                        }
                    }

                    // 右侧：当前激活的正则/大小写/全路径/筛选器标签（点击即可快速关闭）
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("热键 {}", self.desktop.hotkey_label)).weak());

                        if self.query.filter != BuiltinFilter::All {
                            if ui
                                .small_button(format!("筛选:{} ×", self.query.filter.label()))
                                .on_hover_text("点击关闭筛选器")
                                .clicked()
                            {
                                self.query.filter = BuiltinFilter::All;
                                self.trigger_search_now();
                            }
                        }
                        if self.query.match_path {
                            if ui
                                .small_button("全路径 ×")
                                .on_hover_text("点击关闭全路径匹配")
                                .clicked()
                            {
                                self.query.match_path = false;
                                self.trigger_search_now();
                            }
                        }
                        if self.query.case_sensitive {
                            if ui
                                .small_button("区分大小写 ×")
                                .on_hover_text("点击关闭区分大小写")
                                .clicked()
                            {
                                self.query.case_sensitive = false;
                                self.trigger_search_now();
                            }
                        }
                        if self.query.use_regex {
                            if ui
                                .small_button("正则 ×")
                                .on_hover_text("点击关闭正则模式")
                                .clicked()
                            {
                                self.query.use_regex = false;
                                self.trigger_search_now();
                            }
                        }
                    });
                });
            });
    }

    fn render_results_table(&mut self, ctx: &egui::Context) {
        let total_rows = self.controller.total as usize;
        let current_sort = self.query.sort;
        let mut pending_sort: Option<SortField> = None;
        let mut pending_pages_to_fetch: Vec<u64> = Vec::new();
        let mut pending_open: Option<String> = None;
        let mut pending_reveal: Option<String> = None;
        let mut pending_copy: Option<Vec<String>> = None;
        let mut pending_trash: Option<Vec<String>> = None;
        let mut clicked_row_event: Option<(u64, bool, bool)> = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(0)))
            .show(ctx, |ui| {
                let mut builder = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::initial(280.0).at_least(120.0).clip(true))
                    .column(Column::remainder().at_least(180.0).clip(true))
                    .column(Column::initial(92.0).at_least(64.0).clip(true))
                    .column(Column::initial(136.0).at_least(100.0).clip(true))
                    .sense(Sense::click());

                if let Some(target_row) = self.scroll_to_row.take() {
                    builder = builder.scroll_to_row(target_row, None);
                }

                builder
                    .header(22.0, |mut header| {
                        header.col(|ui| {
                            if sort_header_button(ui, "名称", SortField::Name, current_sort) {
                                pending_sort = Some(SortField::Name);
                            }
                        });
                        header.col(|ui| {
                            if sort_header_button(ui, "路径", SortField::FullPath, current_sort) {
                                pending_sort = Some(SortField::FullPath);
                            }
                        });
                        header.col(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if sort_header_button(ui, "大小", SortField::Size, current_sort) {
                                    pending_sort = Some(SortField::Size);
                                }
                            });
                        });
                        header.col(|ui| {
                            if sort_header_button(ui, "修改时间", SortField::Modified, current_sort)
                            {
                                pending_sort = Some(SortField::Modified);
                            }
                        });
                    })
                    .body(|body| {
                        let base_color = ui.visuals().text_color();
                        let weak_color = ui.visuals().weak_text_color();
                        let highlight_color = if ui.visuals().dark_mode {
                            Color32::from_rgb(0xFF, 0xD5, 0x4F)
                        } else {
                            Color32::from_rgb(0x0D, 0x47, 0xA1)
                        };

                        // 百万级虚拟滚动核心：仅遍历当前视口内可见的几十行
                        body.rows(ROW_HEIGHT, total_rows, |mut row| {
                            let row_idx = row.index() as u64;
                            let is_selected = self.selected_rows.contains(&row_idx);
                            row.set_selected(is_selected);

                            let page_idx = row_idx / (PAGE_SIZE as u64);
                            let entry = self.controller.get_row(row_idx);

                            if entry.is_none() {
                                pending_pages_to_fetch.push(page_idx);
                                // 向前预取下一页，快速拖动滚动条更顺滑
                                pending_pages_to_fetch.push(page_idx + 1);
                            }

                            row.col(|ui| {
                                if let Some(e) = entry {
                                    let prefix = if e.kind == EntryKind::Directory {
                                        "📁 "
                                    } else {
                                        "📄 "
                                    };
                                    let job = build_name_layout_job(
                                        e,
                                        prefix,
                                        base_color,
                                        highlight_color,
                                    );
                                    ui.label(job);
                                } else {
                                    ui.label(RichText::new("加载中...").weak());
                                }
                            });

                            row.col(|ui| {
                                if let Some(e) = entry {
                                    let job =
                                        build_dir_layout_job(e, weak_color, highlight_color);
                                    ui.label(job);
                                }
                            });

                            row.col(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if let Some(e) = entry {
                                        if let Some(sz) = e.size_bytes {
                                            ui.label(RichText::new(format_size(sz)).monospace());
                                        }
                                    }
                                });
                            });

                            row.col(|ui| {
                                if let Some(e) = entry {
                                    if let Some(ft) = e.modified_utc {
                                        ui.label(RichText::new(format_filetime(ft)).monospace());
                                    }
                                }
                            });

                            let resp = row.response();
                            if resp.clicked() {
                                let (ctrl, shift) =
                                    ui.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
                                clicked_row_event = Some((row_idx, ctrl, shift));
                            }
                            if resp.double_clicked() {
                                if let Some(e) = entry {
                                    pending_open = Some(entry_full_path_string(e));
                                }
                            }
                            if let Some(e) = entry {
                                let full = entry_full_path_string(e);
                                resp.context_menu(|ui| {
                                    if ui.button("打开 (Enter)").clicked() {
                                        pending_open = Some(full.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button("打开所在目录 (Ctrl+Shift+O)").clicked() {
                                        pending_reveal = Some(full.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button("复制完整路径 (Ctrl+C)").clicked() {
                                        pending_copy = Some(vec![full.clone()]);
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    let del_label = if SAFE_READONLY_MODE {
                                        "移至回收站 (已由只读模式锁定)"
                                    } else {
                                        "移至回收站 (Delete)"
                                    };
                                    if ui.button(del_label).clicked() {
                                        pending_trash = Some(vec![full.clone()]);
                                        ui.close_menu();
                                    }
                                });
                            }
                        });
                    });
            });

        // 应用本帧收集的状态变更
        pending_pages_to_fetch.sort_unstable();
        pending_pages_to_fetch.dedup();
        for p in pending_pages_to_fetch {
            self.controller.ensure_page(p);
        }

        if let Some(field) = pending_sort {
            self.toggle_sort(field);
        }

        if let Some((row_idx, ctrl, shift)) = clicked_row_event {
            if shift {
                if let Some(anchor) = self.anchor_row {
                    let (lo, hi) = if anchor <= row_idx {
                        (anchor, row_idx)
                    } else {
                        (row_idx, anchor)
                    };
                    self.selected_rows.clear();
                    // 防止 Shift 跨选百万行导致卡顿，限制单次范围选中上限为 5000 行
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
        if let Some(paths) = pending_copy {
            match actions::copy_paths_to_clipboard(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(paths) = pending_trash {
            match actions::move_to_recycle_bin(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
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

        // 5. 渲染三段式紧凑布局（顶搜索栏 + 底状态栏 + 中间百万行虚拟表格）
        self.render_top_bar(ctx, search_id);
        self.render_status_bar(ctx);
        self.render_results_table(ctx);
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

/// 基于 rs_protocol::Highlight（UTF-16 半开区间）渲染带加粗高亮的文件名。
fn build_name_layout_job(
    entry: &FileEntry,
    prefix: &str,
    normal_color: Color32,
    hl_color: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = TextFormat::simple(FontId::proportional(13.0), normal_color);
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

    job.append(prefix, 0.0, normal_fmt.clone());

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
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}