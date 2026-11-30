//! 空格键极速预览（QuickLook）：
//! - JSON：复用 `serde_json` 自动格式化缩进 + 词法着色（Key/字符串/数字/布尔分色）；
//! - Markdown：零新增依赖轻量渲染（标题、代码块、行内代码、粗体、引用块、列表、分隔线）；
//! - 纯文本/代码/日志：异步只读前 256 KB 防卡死；
//! - 图片：后台解码后上传 egui 纹理；
//! - 预览内查找（Ctrl+F）：当光标/鼠标在预览区域内按 Ctrl+F，仅在当前预览内容中查找并高亮命中词。

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::mpsc;
use std::thread;

use egui::text::LayoutJob;
use egui::{
    Color32, ColorImage, CornerRadius, FontFamily, FontId, Key, Rect, RichText, Stroke,
    TextFormat, TextureHandle, TextureOptions,
};
use rs_protocol::EntryKind;

use crate::actions;

const MAX_TEXT_PREVIEW_BYTES: usize = 256 * 1024;
const MAX_IMAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TextFlavor {
    Plain,
    Json,
    Markdown,
}

pub enum PreviewPayload {
    Directory {
        size_bytes: Option<u64>,
    },
    Text {
        text: String,
        flavor: TextFlavor,
        truncated: bool,
        file_size: u64,
    },
    Image {
        color_image: ColorImage,
        width: usize,
        height: usize,
        file_size: u64,
    },
    Binary {
        file_size: u64,
        ext: String,
    },
    Error(String),
}

struct LoadedResult {
    path: String,
    payload: PreviewPayload,
}

pub struct PreviewPanel {
    pub open: bool,
    pub find_open: bool,
    find_query: String,
    focus_find_next_frame: bool,
    active_match: usize,
    last_panel_rect: Option<Rect>,

    requested_path: Option<String>,
    loaded_path: Option<String>,
    payload: Option<PreviewPayload>,
    texture: Option<TextureHandle>,
    rx: Option<mpsc::Receiver<LoadedResult>>,
}

impl PreviewPanel {
    pub fn new() -> Self {
        Self {
            open: false,
            find_open: false,
            find_query: String::new(),
            focus_find_next_frame: false,
            active_match: 0,
            last_panel_rect: None,
            requested_path: None,
            loaded_path: None,
            payload: None,
            texture: None,
            rx: None,
        }
    }

    fn find_input_id() -> egui::Id {
        egui::Id::new("rs_preview_find_input")
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if !self.open {
            self.find_open = false;
            self.rx = None;
            self.last_panel_rect = None;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.find_open = false;
        self.rx = None;
        self.last_panel_rect = None;
    }

    pub fn close_find(&mut self) {
        self.find_open = false;
    }

    pub fn open_find(&mut self) {
        if self.open {
            self.find_open = true;
            self.focus_find_next_frame = true;
        }
    }

    pub fn has_find_focus(&self, ctx: &egui::Context) -> bool {
        self.open && self.find_open && ctx.memory(|m| m.has_focus(Self::find_input_id()))
    }

    /// 光标在预览查找框内，或鼠标指针停留在预览面板区域内时，由预览面板接管 Ctrl+F。
    pub fn should_capture_ctrl_f(&self, ctx: &egui::Context) -> bool {
        if !self.open {
            return false;
        }
        if self.has_find_focus(ctx) {
            return true;
        }
        if let (Some(rect), Some(pos)) = (self.last_panel_rect, ctx.pointer_hover_pos()) {
            if rect.contains(pos) {
                return true;
            }
        }
        false
    }

    pub fn sync_selection(
        &mut self,
        target: Option<(String, EntryKind, Option<u64>)>,
        ctx: &egui::Context,
    ) {
        if !self.open {
            return;
        }

        let loaded = self.rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(res) = loaded {
            self.rx = None;
            if self.requested_path.as_deref() == Some(res.path.as_str()) {
                self.texture = if let PreviewPayload::Image {
                    ref color_image, ..
                } = res.payload
                {
                    Some(ctx.load_texture(
                        format!("preview:{}", res.path),
                        color_image.clone(),
                        TextureOptions::LINEAR,
                    ))
                } else {
                    None
                };
                self.loaded_path = Some(res.path);
                self.payload = Some(res.payload);
                self.active_match = 0;
            }
        }

        let Some((path, kind, size_bytes)) = target else {
            self.requested_path = None;
            self.loaded_path = None;
            self.payload = None;
            self.texture = None;
            return;
        };

        if self.requested_path.as_deref() == Some(path.as_str()) {
            return;
        }

        self.requested_path = Some(path.clone());
        self.loaded_path = None;
        self.payload = None;
        self.texture = None;
        self.active_match = 0;

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let ctx_clone = ctx.clone();

        thread::Builder::new()
            .name("rs-preview-loader".into())
            .spawn(move || {
                let payload = load_preview(&path, kind, size_bytes);
                let _ = tx.send(LoadedResult { path, payload });
                ctx_clone.request_repaint();
            })
            .ok();
    }

    /// 必须在 `CentralPanel` 之前调用（egui SidePanel 布局规范）。
    pub fn render(&mut self, ctx: &egui::Context) -> Option<String> {
        if !self.open {
            self.last_panel_rect = None;
            return None;
        }

        let mut action_msg: Option<String> = None;
        let mut close_clicked = false;
        let mut close_find_clicked = false;

        let panel_resp = egui::SidePanel::right("quicklook_preview")
            .resizable(true)
            .default_width(370.0)
            .min_width(240.0)
            .max_width(720.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("极速预览 (Space)").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text("关闭预览 (Esc / Space)")
                            .clicked()
                        {
                            close_clicked = true;
                        }
                        if ui
                            .selectable_label(self.find_open, "查找")
                            .on_hover_text("在当前预览内容中查找 (面板内 Ctrl+F)")
                            .clicked()
                        {
                            self.find_open = !self.find_open;
                            if self.find_open {
                                self.focus_find_next_frame = true;
                            }
                        }
                        if let Some(ref p) = self.requested_path {
                            if ui.small_button("打开").clicked() {
                                match actions::open_entry(p) {
                                    Ok(m) | Err(m) => action_msg = Some(m),
                                }
                            }
                            if ui.small_button("复制路径").clicked() {
                                match actions::copy_paths_to_clipboard(std::slice::from_ref(p)) {
                                    Ok(m) | Err(m) => action_msg = Some(m),
                                }
                            }
                        }
                    });
                });

                // 预览内查找条（仅筛选当前预览文本/JSON/Markdown）
                let total_matches = if let Some(PreviewPayload::Text { ref text, .. }) = self.payload
                {
                    count_case_insensitive_matches(text, self.find_query.trim())
                } else {
                    0
                };

                if self.find_open {
                    ui.separator();
                    ui.horizontal(|ui| {
                        let edit_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.find_query)
                                .id(Self::find_input_id())
                                .desired_width((ui.available_width() - 120.0).max(90.0))
                                .hint_text("预览内查找..."),
                        );
                        if self.focus_find_next_frame {
                            edit_resp.request_focus();
                            self.focus_find_next_frame = false;
                        }
                        if edit_resp.changed() {
                            self.active_match = 0;
                        }

                        if total_matches > 0 {
                            if self.active_match >= total_matches {
                                self.active_match = 0;
                            }
                            let enter_pressed =
                                edit_resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                            let shift_down = ui.input(|i| i.modifiers.shift);
                            if enter_pressed {
                                if shift_down {
                                    self.active_match =
                                        (self.active_match + total_matches - 1) % total_matches;
                                } else {
                                    self.active_match = (self.active_match + 1) % total_matches;
                                }
                            }
                            ui.label(
                                RichText::new(format!("{}/{}", self.active_match + 1, total_matches))
                                    .small()
                                    .monospace(),
                            );
                            if ui.small_button("↑").on_hover_text("上一处").clicked() {
                                self.active_match =
                                    (self.active_match + total_matches - 1) % total_matches;
                            }
                            if ui.small_button("↓").on_hover_text("下一处").clicked() {
                                self.active_match = (self.active_match + 1) % total_matches;
                            }
                        } else if !self.find_query.trim().is_empty() {
                            ui.label(
                                RichText::new("0 处")
                                    .small()
                                    .color(Color32::from_rgb(0xD3, 0x2F, 0x2F)),
                            );
                        }
                        if ui.small_button("×").on_hover_text("关闭查找 (Esc)").clicked() {
                            close_find_clicked = true;
                        }
                    });
                }

                ui.separator();

                let Some(ref req_path) = self.requested_path else {
                    ui.label(RichText::new("未选中条目，使用上下键或点击任意行预览").weak());
                    return;
                };

                ui.label(RichText::new(req_path).small().weak());
                ui.separator();

                if self.loaded_path.as_deref() != Some(req_path.as_str()) {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("正在加载预览...");
                    });
                    return;
                }

                let Some(ref payload) = self.payload else {
                    return;
                };

                let needle = if self.find_open {
                    self.find_query.trim()
                } else {
                    ""
                };

                match payload {
                    PreviewPayload::Directory { size_bytes } => {
                        ui.label(RichText::new("文件夹").strong());
                        if let Some(sz) = size_bytes {
                            ui.label(format!("聚合总大小: {} 字节", format_thousands(*sz)));
                        }
                    }
                    PreviewPayload::Text {
                        text,
                        flavor,
                        truncated,
                        file_size,
                    } => {
                        let flavor_tag = match flavor {
                            TextFlavor::Json => "JSON 格式化着色",
                            TextFlavor::Markdown => "Markdown 渲染",
                            TextFlavor::Plain => "文本预览",
                        };
                        ui.label(
                            RichText::new(if *truncated {
                                format!(
                                    "{flavor_tag}（总计 {} 字节，仅展示前 256 KB）",
                                    format_thousands(*file_size)
                                )
                            } else {
                                format!("{flavor_tag}（{} 字节）", format_thousands(*file_size))
                            })
                            .small()
                            .weak(),
                        );
                        ui.separator();

                        egui::ScrollArea::both()
                            .auto_shrink([false, false])
                            .show(ui, |ui| match flavor {
                                TextFlavor::Json => {
                                    let job = build_json_layout_job(
                                        text,
                                        ui.visuals().dark_mode,
                                        needle,
                                        self.active_match,
                                    );
                                    ui.add(egui::Label::new(job).selectable(true));
                                }
                                TextFlavor::Markdown => {
                                    render_markdown_preview(
                                        ui,
                                        text,
                                        needle,
                                        self.active_match,
                                    );
                                }
                                TextFlavor::Plain => {
                                    let job = build_plain_layout_job(
                                        text,
                                        ui.visuals().text_color(),
                                        needle,
                                        self.active_match,
                                    );
                                    ui.add(egui::Label::new(job).selectable(true));
                                }
                            });
                    }
                    PreviewPayload::Image {
                        width,
                        height,
                        file_size,
                        ..
                    } => {
                        ui.label(
                            RichText::new(format!(
                                "图片 {} × {} px · {} 字节",
                                width,
                                height,
                                format_thousands(*file_size)
                            ))
                            .small()
                            .weak(),
                        );
                        ui.separator();
                        if let Some(tex) = &self.texture {
                            egui::ScrollArea::both()
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let avail = ui.available_size();
                                    let w = *width as f32;
                                    let h = *height as f32;
                                    let scale = (avail.x / w).min(avail.y / h).clamp(0.05, 1.0);
                                    ui.image((tex.id(), egui::vec2(w * scale, h * scale)));
                                });
                        }
                    }
                    PreviewPayload::Binary { file_size, ext } => {
                        ui.label(RichText::new("二进制 / 非文本文件").strong());
                        ui.label(format!(
                            "扩展名: {}",
                            if ext.is_empty() { "(无)" } else { ext }
                        ));
                        ui.label(format!("大小: {} 字节", format_thousands(*file_size)));
                        ui.add_space(6.0);
                        ui.label(RichText::new("可点击右上角「打开」使用系统默认程序查看").weak());
                    }
                    PreviewPayload::Error(err) => {
                        ui.label(RichText::new(err).color(Color32::from_rgb(0xD3, 0x2F, 0x2F)));
                    }
                }
            });

        self.last_panel_rect = Some(panel_resp.response.rect);

        if close_find_clicked {
            self.close_find();
        }
        if close_clicked {
            self.close();
        }
        action_msg
    }
}

fn load_preview(path_str: &str, kind: EntryKind, size_hint: Option<u64>) -> PreviewPayload {
    if kind == EntryKind::Directory {
        return PreviewPayload::Directory {
            size_bytes: size_hint,
        };
    }

    let path = Path::new(path_str);
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return PreviewPayload::Error(format!("无法读取文件信息: {e}")),
    };
    let file_size = meta.len();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if is_image_ext(&ext) {
        if file_size > MAX_IMAGE_FILE_BYTES {
            return PreviewPayload::Binary { file_size, ext };
        }
        match std::fs::read(path).and_then(|bytes| {
            image::load_from_memory(&bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        }) {
            Ok(img) => {
                let rgba = img.to_rgba8();
                let (w, h) = (rgba.width() as usize, rgba.height() as usize);
                let color_image = ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
                return PreviewPayload::Image {
                    color_image,
                    width: w,
                    height: h,
                    file_size,
                };
            }
            Err(e) => return PreviewPayload::Error(format!("图片解码失败: {e}")),
        }
    }

    if is_text_ext(&ext) || file_size <= 64 * 1024 {
        let mut f = match File::open(path) {
            Ok(f) => f,
            Err(e) => return PreviewPayload::Error(format!("打开预览失败: {e}")),
        };
        let mut buf = vec![0u8; MAX_TEXT_PREVIEW_BYTES.min(file_size as usize)];
        let n = match f.read(&mut buf) {
            Ok(n) => n,
            Err(e) => return PreviewPayload::Error(format!("读取内容失败: {e}")),
        };
        buf.truncate(n);
        if !is_text_ext(&ext) && buf.iter().take(2048).any(|&b| b == 0) {
            return PreviewPayload::Binary { file_size, ext };
        }
        let raw_text = String::from_utf8_lossy(&buf).into_owned();
        let truncated = file_size > MAX_TEXT_PREVIEW_BYTES as u64;

        let (text, flavor) = match ext.as_str() {
            "json" => {
                // 未截断时自动用 serde_json 格式化漂亮缩进
                let formatted = if !truncated {
                    serde_json::from_str::<serde_json::Value>(&raw_text)
                        .ok()
                        .and_then(|v| serde_json::to_string_pretty(&v).ok())
                        .unwrap_or(raw_text)
                } else {
                    raw_text
                };
                (formatted, TextFlavor::Json)
            }
            "md" | "markdown" => (raw_text, TextFlavor::Markdown),
            _ => (raw_text, TextFlavor::Plain),
        };

        return PreviewPayload::Text {
            text,
            flavor,
            truncated,
            file_size,
        };
    }

    PreviewPayload::Binary { file_size, ext }
}

fn count_case_insensitive_matches(text: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let lower_text = text.to_lowercase();
    let lower_needle = needle.to_lowercase();
    lower_text.match_indices(&lower_needle).count()
}

fn find_match_ranges(text: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let lower_text = text.to_lowercase();
    let lower_needle = needle.to_lowercase();
    if lower_text.len() != text.len() {
        // Unicode 大小写字节长度不一致时回退正则安全边界
        return regex::RegexBuilder::new(&regex::escape(needle))
            .case_insensitive(true)
            .build()
            .map(|re| re.find_iter(text).map(|m| (m.start(), m.end())).collect())
            .unwrap_or_default();
    }
    lower_text
        .match_indices(&lower_needle)
        .map(|(s, _)| (s, s + lower_needle.len()))
        .collect()
}

fn append_with_search_highlights(
    job: &mut LayoutJob,
    slice: &str,
    base_fmt: &TextFormat,
    needle: &str,
    match_counter: &mut usize,
    active_match: usize,
) {
    if needle.is_empty() {
        job.append(slice, 0.0, base_fmt.clone());
        return;
    }
    let ranges = find_match_ranges(slice, needle);
    if ranges.is_empty() {
        job.append(slice, 0.0, base_fmt.clone());
        return;
    }
    let mut cursor = 0usize;
    for (s, e) in ranges {
        if cursor < s {
            job.append(&slice[cursor..s], 0.0, base_fmt.clone());
        }
        let is_active = *match_counter == active_match;
        *match_counter += 1;
        let mut hl_fmt = base_fmt.clone();
        hl_fmt.background = if is_active {
            Color32::from_rgb(0xFF, 0x98, 0x00)
        } else {
            Color32::from_rgb(0xFF, 0xF1, 0x76)
        };
        hl_fmt.color = Color32::BLACK;
        job.append(&slice[s..e], 0.0, hl_fmt);
        cursor = e;
    }
    if cursor < slice.len() {
        job.append(&slice[cursor..], 0.0, base_fmt.clone());
    }
}

fn build_plain_layout_job(
    text: &str,
    base_color: Color32,
    needle: &str,
    active_match: usize,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = TextFormat::simple(FontId::monospace(12.0), base_color);
    let mut counter = 0usize;
    append_with_search_highlights(&mut job, text, &fmt, needle, &mut counter, active_match);
    job
}

/// 零依赖 JSON 词法着色（Key 蓝 / 字符串 绿 / 数字 橙 / 布尔与 null 紫 / 标点 灰）+ 预览内查找高亮。
fn build_json_layout_job(
    text: &str,
    dark_mode: bool,
    needle: &str,
    active_match: usize,
) -> LayoutJob {
    let (key_c, str_c, num_c, kw_c, punct_c) = if dark_mode {
        (
            Color32::from_rgb(0x64, 0xB5, 0xF6),
            Color32::from_rgb(0x81, 0xC7, 0x84),
            Color32::from_rgb(0xFF, 0xB7, 0x4D),
            Color32::from_rgb(0xCE, 0x93, 0xD8),
            Color32::from_rgb(0xB0, 0xBE, 0xC5),
        )
    } else {
        (
            Color32::from_rgb(0x0D, 0x47, 0xA1),
            Color32::from_rgb(0x2E, 0x7D, 0x32),
            Color32::from_rgb(0xE6, 0x51, 0x00),
            Color32::from_rgb(0x6A, 0x1B, 0x9A),
            Color32::from_rgb(0x45, 0x5A, 0x64),
        )
    };

    let mut job = LayoutJob::default();
    let mut counter = 0usize;
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            // 判断字符串后是否紧跟冒号以区分 Key / Value
            let mut look = i;
            while look < len && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            let color = if look < len && bytes[look] == b':' {
                key_c
            } else {
                str_c
            };
            let fmt = TextFormat::simple(FontId::monospace(12.0), color);
            append_with_search_highlights(
                &mut job,
                &text[start..i],
                &fmt,
                needle,
                &mut counter,
                active_match,
            );
        } else if b == b'-' || b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                i += 1;
            }
            let fmt = TextFormat::simple(FontId::monospace(12.0), num_c);
            append_with_search_highlights(
                &mut job,
                &text[start..i],
                &fmt,
                needle,
                &mut counter,
                active_match,
            );
        } else if b.is_ascii_alphabetic() {
            let start = i;
            i += 1;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let fmt = TextFormat::simple(FontId::monospace(12.0), kw_c);
            append_with_search_highlights(
                &mut job,
                &text[start..i],
                &fmt,
                needle,
                &mut counter,
                active_match,
            );
        } else {
            let start = i;
            let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
            let fmt = TextFormat::simple(FontId::monospace(12.0), punct_c);
            append_with_search_highlights(
                &mut job,
                &text[start..i],
                &fmt,
                needle,
                &mut counter,
                active_match,
            );
        }
    }

    job
}

/// 零依赖轻量 Markdown 渲染（支持标题、代码块、引用块、列表、粗体、行内代码、分隔线 + 预览内查找高亮）。
fn render_markdown_preview(ui: &mut egui::Ui, text: &str, needle: &str, active_match: usize) {
    let base_color = ui.visuals().text_color();
    let weak_color = ui.visuals().weak_text_color();
    let dark = ui.visuals().dark_mode;
    let code_bg = if dark {
        Color32::from_rgb(0x23, 0x27, 0x2E)
    } else {
        Color32::from_rgb(0xF3, 0xF5, 0xF8)
    };
    let quote_c = if dark {
        Color32::from_rgb(0x64, 0xB5, 0xF6)
    } else {
        Color32::from_rgb(0x19, 0x76, 0xD2)
    };

    let mut match_counter = 0usize;
    let mut in_code_block = false;
    let mut code_buf = String::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if in_code_block {
                let job = build_plain_layout_job_with_counter(
                    code_buf.trim_end_matches('\n'),
                    base_color,
                    needle,
                    &mut match_counter,
                    active_match,
                );
                egui::Frame::new()
                    .fill(code_bg)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(job).selectable(true));
                    });
                ui.add_space(4.0);
                code_buf.clear();
                in_code_block = false;
            } else {
                in_code_block = true;
            }
            continue;
        }

        if in_code_block {
            code_buf.push_str(line);
            code_buf.push('\n');
            continue;
        }

        if trimmed.is_empty() {
            ui.add_space(4.0);
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            ui.separator();
            continue;
        }

        // 标题 # / ## / ###
        if let Some(rest) = trimmed.strip_prefix("### ") {
            render_md_inline_line(
                ui,
                rest,
                14.5,
                true,
                base_color,
                code_bg,
                needle,
                &mut match_counter,
                active_match,
            );
            ui.add_space(2.0);
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            render_md_inline_line(
                ui,
                rest,
                16.5,
                true,
                base_color,
                code_bg,
                needle,
                &mut match_counter,
                active_match,
            );
            ui.add_space(3.0);
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            render_md_inline_line(
                ui,
                rest,
                19.0,
                true,
                base_color,
                code_bg,
                needle,
                &mut match_counter,
                active_match,
            );
            ui.separator();
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            egui::Frame::new()
                .stroke(Stroke::new(1.0_f32, quote_c))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    render_md_inline_line(
                        ui,
                        rest,
                        12.5,
                        false,
                        weak_color,
                        code_bg,
                        needle,
                        &mut match_counter,
                        active_match,
                    );
                });
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("•").strong());
                render_md_inline_line(
                    ui,
                    rest,
                    13.0,
                    false,
                    base_color,
                    code_bg,
                    needle,
                    &mut match_counter,
                    active_match,
                );
            });
        } else {
            render_md_inline_line(
                ui,
                line,
                13.0,
                false,
                base_color,
                code_bg,
                needle,
                &mut match_counter,
                active_match,
            );
        }
    }

    if in_code_block && !code_buf.is_empty() {
        let job = build_plain_layout_job_with_counter(
            code_buf.trim_end_matches('\n'),
            base_color,
            needle,
            &mut match_counter,
            active_match,
        );
        egui::Frame::new()
            .fill(code_bg)
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                ui.add(egui::Label::new(job).selectable(true));
            });
    }
}

fn build_plain_layout_job_with_counter(
    text: &str,
    base_color: Color32,
    needle: &str,
    match_counter: &mut usize,
    active_match: usize,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = TextFormat::simple(FontId::monospace(12.0), base_color);
    append_with_search_highlights(&mut job, text, &fmt, needle, match_counter, active_match);
    job
}

/// 渲染单行 Markdown（支持行内 `code`、**bold** 以及查找关键词高亮）。
#[allow(clippy::too_many_arguments)]
fn render_md_inline_line(
    ui: &mut egui::Ui,
    line: &str,
    size: f32,
    force_bold: bool,
    color: Color32,
    code_bg: Color32,
    needle: &str,
    match_counter: &mut usize,
    active_match: usize,
) {
    let mut job = LayoutJob::default();
    let normal_font = if force_bold {
        FontId::new(size, FontFamily::Name("bold".into()))
    } else {
        FontId::proportional(size)
    };
    let bold_font = FontId::new(size, FontFamily::Name("bold".into()));
    let normal_fmt = TextFormat::simple(normal_font, color);
    let bold_fmt = TextFormat::simple(bold_font, color);
    let inline_code_fmt = TextFormat {
        font_id: FontId::monospace((size - 0.5).max(11.0)),
        color,
        background: code_bg,
        ..Default::default()
    };

    let mut rest = line;
    while !rest.is_empty() {
        let next_code = rest.find('`');
        let next_bold = rest.find("**");
        let next = match (next_code, next_bold) {
            (Some(c), Some(b)) if c < b => Some((true, c)),
            (Some(c), None) => Some((true, c)),
            (_, Some(b)) => Some((false, b)),
            (None, None) => None,
        };
        match next {
            Some((true, c)) => {
                if c > 0 {
                    append_with_search_highlights(
                        &mut job,
                        &rest[..c],
                        &normal_fmt,
                        needle,
                        match_counter,
                        active_match,
                    );
                }
                let after = &rest[c + 1..];
                if let Some(end) = after.find('`') {
                    append_with_search_highlights(
                        &mut job,
                        &after[..end],
                        &inline_code_fmt,
                        needle,
                        match_counter,
                        active_match,
                    );
                    rest = &after[end + 1..];
                } else {
                    append_with_search_highlights(
                        &mut job,
                        &rest[c..],
                        &normal_fmt,
                        needle,
                        match_counter,
                        active_match,
                    );
                    break;
                }
            }
            Some((false, b)) => {
                if b > 0 {
                    append_with_search_highlights(
                        &mut job,
                        &rest[..b],
                        &normal_fmt,
                        needle,
                        match_counter,
                        active_match,
                    );
                }
                let after = &rest[b + 2..];
                if let Some(end) = after.find("**") {
                    append_with_search_highlights(
                        &mut job,
                        &after[..end],
                        &bold_fmt,
                        needle,
                        match_counter,
                        active_match,
                    );
                    rest = &after[end + 2..];
                } else {
                    append_with_search_highlights(
                        &mut job,
                        &rest[b..],
                        &normal_fmt,
                        needle,
                        match_counter,
                        active_match,
                    );
                    break;
                }
            }
            None => {
                append_with_search_highlights(
                    &mut job,
                    rest,
                    &normal_fmt,
                    needle,
                    match_counter,
                    active_match,
                );
                break;
            }
        }
    }

    ui.add(egui::Label::new(job).selectable(true).wrap());
}

fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp")
}

fn is_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "md"
            | "markdown"
            | "rs"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "css"
            | "js"
            | "ts"
            | "py"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "java"
            | "go"
            | "ps1"
            | "sh"
            | "bat"
            | "ini"
            | "cfg"
            | "conf"
            | "log"
            | "csv"
            | "sql"
            | "gitignore"
            | "gitattributes"
    )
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
