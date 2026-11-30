//! 单文件 / 批量重命名弹窗模块（从 ui.rs 拆出）。

use egui::{Align, Color32, Key, Layout, RichText};

use crate::actions;

pub struct BatchRenameDialog {
    /// `(原完整路径, 原文件名)`
    pub targets: Vec<(String, String)>,
    pub find: String,
    pub replace: String,
    pub prefix: String,
    pub suffix: String,
    pub add_index: bool,
    pub single_name: String,
    pub just_opened: bool,
}

impl BatchRenameDialog {
    pub fn open_for(targets: Vec<(String, String)>) -> Self {
        let single_name = if targets.len() == 1 {
            targets[0].1.clone()
        } else {
            String::new()
        };
        Self {
            targets,
            find: String::new(),
            replace: String::new(),
            prefix: String::new(),
            suffix: String::new(),
            add_index: false,
            single_name,
            just_opened: true,
        }
    }

    pub fn preview_name(&self, original_name: &str, idx: usize) -> String {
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

    pub fn build_plans(&self) -> Vec<(String, String)> {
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

/// 渲染重命名弹窗；返回 `(是否关闭弹窗, 若确认则返回待执行重命名计划)`。
pub fn render(
    ctx: &egui::Context,
    dlg: &mut BatchRenameDialog,
) -> (bool, Option<Vec<(String, String)>>) {
    let mut close_dialog = false;
    let mut execute_plans: Option<Vec<(String, String)>> = None;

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
                        egui::TextEdit::singleline(&mut dlg.single_name).desired_width(360.0),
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
                        ui.add(egui::TextEdit::singleline(&mut dlg.find).desired_width(340.0));
                        ui.end_row();

                        ui.label("替换为：");
                        ui.add(egui::TextEdit::singleline(&mut dlg.replace).desired_width(340.0));
                        ui.end_row();

                        ui.label("添加前缀：");
                        ui.add(egui::TextEdit::singleline(&mut dlg.prefix).desired_width(340.0));
                        ui.end_row();

                        ui.label("添加后缀：");
                        ui.add(egui::TextEdit::singleline(&mut dlg.suffix).desired_width(340.0));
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
                            RichText::new(format!("... 其余 {} 项省略", dlg.targets.len() - 8))
                                .weak(),
                        );
                    }
                });
            }

            if actions::is_readonly_mode() {
                ui.separator();
                ui.label(
                    RichText::new(
                        "提示：当前处于只读保护模式（点击主界面左下角「只读保护」可解锁），点击确认不会修改真实磁盘文件。",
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

    (close_dialog, execute_plans)
}
