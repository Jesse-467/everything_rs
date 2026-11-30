//! 重复文件清理（微信/浏览器/下载数字后缀副本）：
//! 1. 使用正则匹配带数字序号后缀的副本文件（如 `报告(1).pdf`、`照片 (2).jpg`、`文档（1）.docx`）；
//! 2. 反查对应的无括号原文件名称，一并拉取同尺寸候选；
//! 3. 先按精确字节大小 `size_bytes` 预过滤，再使用 `rayon` 并发流式计算 MD5；
//! 4. 相同 `(size_bytes, md5)` 分组内：优先保留无副本后缀的原名，其次取字符串最小者为原件，其余标为可删副本；
//! 5. 严格受 `actions::is_readonly_mode()` 保护，删除仅移至系统回收站。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

use egui::{Align, Color32, Layout, RichText};
use md5::{Digest, Md5};
use rayon::prelude::*;
use regex::Regex;
use rs_protocol::{
    Direction, Duplicates, EntryKind, FetchPage, FileEntry, Filter, MatchMode, Op, Program, Search,
    Sort, SortField, TextField, VolumeIds, MAX_PAGE,
};

use crate::actions;
use crate::client::SearchClient;

/// 默认匹配 Windows / 微信 / 浏览器数字序号副本：`name(1).ext` / `name (2).ext` / `name（1）.ext`
const DEFAULT_DUP_REGEX: &str = r"^(.+?)(?: ?\((\d+)\)|（(\d+)）)(\.[^.]+)?$";

#[derive(Clone)]
pub struct DupEntry {
    pub full_path: String,
    #[allow(dead_code)]
    pub name: String,
    pub size_bytes: u64,
    pub has_copy_suffix: bool,
}

pub struct DupItem {
    pub entry: DupEntry,
    pub checked: bool,
}

pub struct DupGroup {
    pub md5_hex: String,
    pub size_bytes: u64,
    pub keeper: DupEntry,
    pub duplicates: Vec<DupItem>,
}

enum DedupEvent {
    Progress(String),
    Finished(Result<Vec<DupGroup>, String>),
}

pub struct DedupWindow {
    pub open: bool,
    pub dir_filter: String,
    pub pattern: String,
    scanning: bool,
    progress_text: String,
    error: Option<String>,
    groups: Vec<DupGroup>,
    rx: Option<mpsc::Receiver<DedupEvent>>,
}

impl DedupWindow {
    pub fn new() -> Self {
        Self {
            open: false,
            dir_filter: String::new(),
            pattern: DEFAULT_DUP_REGEX.to_owned(),
            scanning: false,
            progress_text: String::new(),
            error: None,
            groups: Vec::new(),
            rx: None,
        }
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// 渲染窗口；返回 `Some((toast_msg, need_refresh_snapshot))` 表示有清理或状态提示产生。
    pub fn render(
        &mut self,
        ctx: &egui::Context,
        client: &Arc<dyn SearchClient>,
    ) -> Option<(String, bool)> {
        if let Some(rx) = &self.rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    DedupEvent::Progress(msg) => {
                        self.progress_text = msg;
                    }
                    DedupEvent::Finished(res) => {
                        self.scanning = false;
                        self.rx = None;
                        match res {
                            Ok(groups) => {
                                self.error = None;
                                self.progress_text = if groups.is_empty() {
                                    "扫描完成：未发现 MD5 一致的重复副本".to_owned()
                                } else {
                                    format!("扫描完成：发现 {} 组重复文件", groups.len())
                                };
                                self.groups = groups;
                            }
                            Err(e) => {
                                self.error = Some(e);
                                self.progress_text.clear();
                            }
                        }
                        break;
                    }
                }
            }
        }

        if !self.open {
            return None;
        }

        let mut outcome: Option<(String, bool)> = None;
        let mut is_open = self.open;
        let mut start_scan = false;
        let mut execute_clean = false;

        egui::Window::new("重复文件清理（副本识别 + 并发 MD5 校验）")
            .open(&mut is_open)
            .resizable(true)
            .default_size([760.0, 500.0])
            .min_size([540.0, 340.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("目录限定（可选）：");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.dir_filter)
                            .desired_width(240.0)
                            .hint_text("如 WeChat Files 或 Download，留空查全盘"),
                    );
                    if ui
                        .add_enabled(!self.scanning, egui::Button::new("开始扫描副本"))
                        .clicked()
                    {
                        start_scan = true;
                    }
                    if !self.groups.is_empty() && !self.scanning {
                        if ui.small_button("全选副本").clicked() {
                            for g in &mut self.groups {
                                for d in &mut g.duplicates {
                                    d.checked = true;
                                }
                            }
                        }
                        if ui.small_button("取消全选").clicked() {
                            for g in &mut self.groups {
                                for d in &mut g.duplicates {
                                    d.checked = false;
                                }
                            }
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label(RichText::new("匹配正则：").small().weak());
                    ui.add(
                        egui::TextEdit::singleline(&mut self.pattern)
                            .desired_width(420.0)
                            .font(egui::FontId::monospace(11.5)),
                    );
                    if ui.small_button("恢复默认").clicked() {
                        self.pattern = DEFAULT_DUP_REGEX.to_owned();
                    }
                });

                if self.scanning {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&self.progress_text);
                    });
                } else if let Some(ref err) = self.error {
                    ui.label(RichText::new(err).color(Color32::from_rgb(0xD3, 0x2F, 0x2F)));
                } else if !self.progress_text.is_empty() {
                    ui.label(RichText::new(&self.progress_text).weak());
                }

                ui.separator();

                let mut total_checked = 0usize;
                let mut total_reclaim: u64 = 0;
                for g in &self.groups {
                    for d in &g.duplicates {
                        if d.checked {
                            total_checked += 1;
                            total_reclaim += d.entry.size_bytes;
                        }
                    }
                }

                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - 42.0).max(140.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (g_idx, group) in self.groups.iter_mut().enumerate() {
                            ui.group(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "组 #{} · {} · MD5: {}",
                                            g_idx + 1,
                                            format_size(group.size_bytes),
                                            group.md5_hex
                                        ))
                                        .strong(),
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("  [保留原件]")
                                            .color(Color32::from_rgb(0x2E, 0x7D, 0x32))
                                            .strong(),
                                    );
                                    ui.label(&group.keeper.full_path);
                                });
                                for item in &mut group.duplicates {
                                    ui.horizontal(|ui| {
                                        ui.checkbox(&mut item.checked, "");
                                        ui.label(
                                            RichText::new("[副本]")
                                                .color(Color32::from_rgb(0xC6, 0x28, 0x28)),
                                        );
                                        ui.label(&item.entry.full_path);
                                    });
                                }
                            });
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    let ro = actions::is_readonly_mode();
                    if ro {
                        ui.label(
                            RichText::new("当前处于只读保护（请先点主界面左下角切换为“可修改模式”后再清理）")
                                .color(Color32::from_rgb(0xE6, 0x51, 0x00))
                                .small(),
                        );
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "已选 {total_checked} 个副本，可释放 {}",
                                format_size(total_reclaim)
                            ))
                            .strong(),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn_label = if ro {
                            format!("移至回收站 ({total_checked} 项，只读锁定)")
                        } else {
                            format!("一键移至回收站 ({total_checked} 项)")
                        };
                        if ui
                            .add_enabled(
                                !self.scanning && total_checked > 0,
                                egui::Button::new(btn_label),
                            )
                            .clicked()
                        {
                            execute_clean = true;
                        }
                    });
                });
            });

        self.open = is_open;

        if start_scan {
            self.start_scan(Arc::clone(client), ctx.clone());
        }

        if execute_clean {
            let paths: Vec<String> = self
                .groups
                .iter()
                .flat_map(|g| g.duplicates.iter())
                .filter(|d| d.checked)
                .map(|d| d.entry.full_path.clone())
                .collect();

            match actions::move_to_recycle_bin(&paths) {
                Ok(msg) => {
                    let deleted_set: HashSet<String> = paths.into_iter().collect();
                    for g in &mut self.groups {
                        g.duplicates.retain(|d| !deleted_set.contains(&d.entry.full_path));
                    }
                    self.groups.retain(|g| !g.duplicates.is_empty());
                    self.progress_text = msg.clone();
                    outcome = Some((msg, true));
                }
                Err(err) => {
                    outcome = Some((err, false));
                }
            }
        }

        outcome
    }

    fn start_scan(&mut self, client: Arc<dyn SearchClient>, ctx: egui::Context) {
        let re = match Regex::new(&self.pattern) {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(format!("正则表达式无效: {e}"));
                return;
            }
        };

        self.scanning = true;
        self.error = None;
        self.groups.clear();
        self.progress_text = "正在向索引服务检索带括号副本文件...".to_owned();

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);

        let dir_filter = self.dir_filter.trim().to_owned();
        let pattern = self.pattern.clone();

        thread::Builder::new()
            .name("rs-dedup-scanner".into())
            .spawn(move || {
                let res = run_dedup_pipeline(client.as_ref(), &dir_filter, &pattern, &re, &tx, &ctx);
                let _ = tx.send(DedupEvent::Finished(res));
                ctx.request_repaint();
            })
            .ok();
    }
}

fn run_dedup_pipeline(
    client: &dyn SearchClient,
    dir_filter: &str,
    pattern: &str,
    re: &Regex,
    tx: &mpsc::Sender<DedupEvent>,
    ctx: &egui::Context,
) -> Result<Vec<DupGroup>, String> {
    let req_counter = AtomicU64::new(900_000);
    let alloc_id = || req_counter.fetch_add(1, Ordering::Relaxed);

    // 1. 检索所有符合数字后缀副本正则的文件
    let mut ops = vec![
        Op::Text {
            field: TextField::Name,
            mode: MatchMode::Regex,
            pattern: pattern.to_owned(),
        },
        Op::Where(Filter::Kind(EntryKind::File)),
        Op::And,
    ];
    if !dir_filter.is_empty() {
        ops.push(Op::Text {
            field: TextField::FullPath,
            mode: MatchMode::Contains,
            pattern: dir_filter.to_owned(),
        });
        ops.push(Op::And);
    }

    let candidate_rows = fetch_all_matching(client, &alloc_id, ops)?;
    let _ = tx.send(DedupEvent::Progress(format!(
        "命中 {} 个疑似副本，正在反查对应的无括号原文件...",
        candidate_rows.len()
    )));
    ctx.request_repaint();

    // 2. 提取期望的原文件名（去掉 `(N)` 后缀）去重集合
    let mut expected_originals: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut all_candidates: Vec<DupEntry> = Vec::with_capacity(candidate_rows.len());

    for row in candidate_rows {
        let full = String::from_utf16_lossy(&row.full_path);
        let name_start = (row.name_start as usize).min(row.full_path.len());
        let name = String::from_utf16_lossy(&row.full_path[name_start..]);
        let Some(sz) = row.size_bytes else {
            continue;
        };
        if let Some(orig_name) = extract_original_name(re, &name) {
            expected_originals.insert(orig_name);
        }
        if seen_paths.insert(full.clone()) {
            all_candidates.push(DupEntry {
                full_path: full,
                name,
                size_bytes: sz,
                has_copy_suffix: true,
            });
        }
    }

    // 3. 分批反查无括号原文件（每批最多 40 个名字用 OR 组合，严格控制在 128 条 Op 上限内）
    let orig_list: Vec<String> = expected_originals.into_iter().collect();
    for chunk in orig_list.chunks(40) {
        let mut ops = Vec::with_capacity(chunk.len() * 2 + 4);
        for (i, orig_name) in chunk.iter().enumerate() {
            ops.push(Op::Text {
                field: TextField::Name,
                mode: MatchMode::Contains,
                pattern: orig_name.clone(),
            });
            if i > 0 {
                ops.push(Op::Or);
            }
        }
        ops.push(Op::Where(Filter::Kind(EntryKind::File)));
        ops.push(Op::And);
        if !dir_filter.is_empty() {
            ops.push(Op::Text {
                field: TextField::FullPath,
                mode: MatchMode::Contains,
                pattern: dir_filter.to_owned(),
            });
            ops.push(Op::And);
        }

        if let Ok(orig_rows) = fetch_all_matching(client, &alloc_id, ops) {
            for row in orig_rows {
                let full = String::from_utf16_lossy(&row.full_path);
                let name_start = (row.name_start as usize).min(row.full_path.len());
                let name = String::from_utf16_lossy(&row.full_path[name_start..]);
                let Some(sz) = row.size_bytes else {
                    continue;
                };
                // 精确匹配原文件名，排除 Contains 带来的无关子串命中
                if chunk.iter().any(|c| c.eq_ignore_ascii_case(&name)) && seen_paths.insert(full.clone())
                {
                    let has_copy_suffix = re.is_match(&name);
                    all_candidates.push(DupEntry {
                        full_path: full,
                        name,
                        size_bytes: sz,
                        has_copy_suffix,
                    });
                }
            }
        }
    }

    // 4. 按精确字节大小预分组，剔除唯一大小的文件（避免无效磁盘哈希）
    let mut by_size: HashMap<u64, Vec<DupEntry>> = HashMap::new();
    for entry in all_candidates {
        by_size.entry(entry.size_bytes).or_default().push(entry);
    }
    let to_hash: Vec<DupEntry> = by_size
        .into_values()
        .filter(|group| group.len() >= 2)
        .flatten()
        .collect();

    if to_hash.is_empty() {
        return Ok(Vec::new());
    }

    let _ = tx.send(DedupEvent::Progress(format!(
        "同大小候选 {} 个，正在使用多线程并发计算 MD5...",
        to_hash.len()
    )));
    ctx.request_repaint();

    // 5. Rayon 并发流式计算文件 MD5
    let hashed: Vec<(u64, String, DupEntry)> = to_hash
        .into_par_iter()
        .filter_map(|entry| {
            let md5_hex = compute_file_md5(Path::new(&entry.full_path))?;
            Some((entry.size_bytes, md5_hex, entry))
        })
        .collect();

    // 6. 按 (size_bytes, md5_hex) 聚合真正完全一致的重复文件组
    let mut by_hash: HashMap<(u64, String), Vec<DupEntry>> = HashMap::new();
    for (sz, md5_hex, entry) in hashed {
        by_hash.entry((sz, md5_hex)).or_default().push(entry);
    }

    let mut groups: Vec<DupGroup> = Vec::new();
    for ((size_bytes, md5_hex), mut items) in by_hash {
        if items.len() < 2 {
            continue;
        }
        // 原文件判定：优先保留无数字后缀的原名；同级按完整路径字典序较小者为原文件
        items.sort_by(|a, b| {
            a.has_copy_suffix
                .cmp(&b.has_copy_suffix)
                .then_with(|| a.full_path.cmp(&b.full_path))
        });

        let keeper = items.remove(0);
        let duplicates = items
            .into_iter()
            .map(|entry| DupItem {
                entry,
                checked: true,
            })
            .collect();

        groups.push(DupGroup {
            md5_hex,
            size_bytes,
            keeper,
            duplicates,
        });
    }

    // 按可释放空间降序排列，大文件优先展示
    groups.sort_by(|a, b| {
        let ra = a.size_bytes * (a.duplicates.len() as u64);
        let rb = b.size_bytes * (b.duplicates.len() as u64);
        rb.cmp(&ra)
    });

    Ok(groups)
}

fn fetch_all_matching(
    client: &dyn SearchClient,
    alloc_id: &dyn Fn() -> u64,
    ops: Vec<Op>,
) -> Result<Vec<FileEntry>, String> {
    let program: Program = ops
        .try_into()
        .map_err(|_| "查询指令超过协议上限".to_owned())?;
    let search = Search {
        volumes: VolumeIds::default(),
        program,
        case_sensitive: false,
        sort: Sort {
            field: SortField::Size,
            direction: Direction::Desc,
        },
        duplicates: Duplicates::Off,
    };
    let ready = client
        .search(alloc_id(), search)
        .map_err(|f| format!("检索失败 (code={}): {}", f.code.0, f.message))?;

    let mut rows = Vec::with_capacity(ready.total.min(50_000) as usize);
    let mut offset = 0u64;
    // 安全上限防止异常全盘通配符撑爆内存
    while offset < ready.total && rows.len() < 100_000 {
        let page = client
            .fetch_page(
                alloc_id(),
                FetchPage {
                    snapshot: ready.snapshot,
                    offset,
                    limit: MAX_PAGE,
                },
            )
            .map_err(|f| format!("分页拉取失败 (code={}): {}", f.code.0, f.message))?;
        let count = page.rows.len();
        rows.extend_from_slice(&page.rows);
        match page.next_offset {
            Some(next) if next > offset && count > 0 => offset = next,
            _ => break,
        }
    }
    let _ = client.release(alloc_id(), ready.snapshot);
    Ok(rows)
}

fn extract_original_name(re: &Regex, name: &str) -> Option<String> {
    let caps = re.captures(name)?;
    let stem = caps.get(1)?.as_str();
    let ext = caps.get(4).map_or("", |m| m.as_str());
    Some(format!("{stem}{ext}"))
}

fn compute_file_md5(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Md5::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Some(hex)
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
