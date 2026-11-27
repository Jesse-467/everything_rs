#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod client;
mod desktop;
mod mock_client;
mod pipe_client;
mod query;
mod storage;
mod ui;

use std::sync::Arc;

use client::SearchClient;
use mock_client::MockSearchClient;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("rs-search (MVP)")
            .with_inner_size([1080.0, 660.0])
            .with_min_inner_size([640.0, 380.0]),
        ..Default::default()
    };

    // 第 1~3 阶段使用百万级内存 MockSearchClient；
    // 第 4 阶段联调时，仅需将此处替换为 PipeSearchClient::default_pipe() 即可。
    let client: Arc<dyn SearchClient> = Arc::new(MockSearchClient::new(1_000_000));

    eframe::run_native(
        "rs-search",
        options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            configure_compact_style(&cc.egui_ctx);
            Ok(Box::new(ui::RsSearchApp::new(cc, client)))
        }),
    )
}

/// 优先加载 Windows 系统自带中文字体及粗体（用于关键词加粗高亮），零额外打包体积。
fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let regular_candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
    ];
    let mut loaded_regular = false;
    for path in regular_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "sys_cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "sys_cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("sys_cjk".to_owned());
            loaded_regular = true;
            break;
        }
    }

    let bold_candidates = [
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\msyhbd.ttf",
        r"C:\Windows\Fonts\segoeuib.ttf",
    ];
    let mut bold_chain = Vec::new();
    for path in bold_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "sys_cjk_bold".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            bold_chain.push("sys_cjk_bold".to_owned());
            break;
        }
    }
    if loaded_regular {
        bold_chain.push("sys_cjk".to_owned());
    }
    if let Some(default_prop) = fonts.families.get(&egui::FontFamily::Proportional).cloned() {
        for f in default_prop {
            if !bold_chain.contains(&f) {
                bold_chain.push(f);
            }
        }
    }
    fonts
        .families
        .insert(egui::FontFamily::Name("bold".into()), bold_chain);

    ctx.set_fonts(fonts);
}

/// 复刻 Everything 风格的高信息密度、克制紧凑视觉参数。
fn configure_compact_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(6.0, 2.0);
    style.spacing.button_padding = egui::vec2(6.0, 2.0);
    style.spacing.interact_size.y = 20.0;
    style.spacing.scroll.bar_width = 10.0;
    style.visuals.striped = false;
    ctx.set_style(style);
}