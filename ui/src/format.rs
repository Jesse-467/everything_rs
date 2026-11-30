//! 条目格式化、UTF-16 关键词高亮排版与矢量文件/文件夹图标绘制（从 ui.rs 拆出复用）。

use egui::text::LayoutJob;
use egui::{
    Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, TextFormat,
};
use rs_protocol::{EntryKind, FileEntry, Highlight, TextField};

const WINDOWS_EPOCH_DIFF_SECS: i64 = 11_644_473_600;

/// 纯矢量绘制高清 14x14 文件/文件夹图标（零外部图片依赖，清晰区分文件夹与文件）。
pub fn draw_entry_icon(ui: &mut egui::Ui, entry: &FileEntry) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(15.0, 14.0), Sense::hover());
    let painter = ui.painter();

    if entry.kind == EntryKind::Directory {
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

pub fn entry_full_path_string(entry: &FileEntry) -> String {
    String::from_utf16_lossy(&entry.full_path)
}

pub fn entry_name_string(entry: &FileEntry) -> String {
    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    String::from_utf16_lossy(&entry.full_path[name_start..])
}

pub fn entry_dir_string(entry: &FileEntry) -> String {
    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    let dir_end =
        if name_start > 3 && entry.full_path.get(name_start - 1) == Some(&(b'\\' as u16)) {
            name_start - 1
        } else {
            name_start
        };
    String::from_utf16_lossy(&entry.full_path[..dir_end])
}

/// 基于 rs_protocol::Highlight（UTF-16 半开区间）渲染带加粗高亮的文件名。
pub fn build_name_layout_job(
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
        background: Color32::from_rgba_unmultiplied(hl_color.r(), hl_color.g(), hl_color.b(), 28),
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
pub fn build_dir_layout_job(
    entry: &FileEntry,
    normal_color: Color32,
    hl_color: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = TextFormat::simple(FontId::proportional(12.5), normal_color);
    let bold_fmt = TextFormat {
        font_id: FontId::new(12.5, egui::FontFamily::Name("bold".into())),
        color: hl_color,
        background: Color32::from_rgba_unmultiplied(hl_color.r(), hl_color.g(), hl_color.b(), 24),
        ..Default::default()
    };

    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    let dir_end =
        if name_start > 3 && entry.full_path.get(name_start - 1) == Some(&(b'\\' as u16)) {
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

pub fn format_size(bytes: u64) -> String {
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

pub fn format_filetime(ft: i64) -> String {
    let unix_secs = ft / 10_000_000 - WINDOWS_EPOCH_DIFF_SECS;
    chrono::DateTime::from_timestamp(unix_secs, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "-".to_owned())
}

pub fn format_thousands(n: u64) -> String {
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
