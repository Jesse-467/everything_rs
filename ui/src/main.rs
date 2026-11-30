#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod client;
mod dedup;
mod desktop;
mod format;
mod mock_client;
mod pipe_client;
mod preview;
mod query;
mod rename_dialog;
mod service_launcher;
mod storage;
mod ui;

use std::sync::Arc;

use client::SearchClient;
use mock_client::MockSearchClient;
use pipe_client::PipeSearchClient;
use service_launcher::ServiceScope;

/// 单 `.exe` 多入口分发：
/// - `--service-scm ...`     : 由 Windows SCM 拉起作为 SYSTEM 常驻服务运行（带 `.db` 落盘与 USN 续传）
/// - `--service-console ...` : 便携临时模式，由 GUI 通过 UAC 无黑框拉起并绑定 `--parent-pid`
/// - `--install-service ...` : 一次 UAC 将自身复制到 `C:\ProgramData\RsSearch\rs-search.exe` 并注册系统服务
/// - `--uninstall-service`   : 停止并卸载系统服务
/// - 无服务参数              : 以普通用户权限（asInvoker）启动 GUI
#[cfg(windows)]
fn try_dispatch_service_mode(args: &[String]) -> Option<i32> {
    use std::path::PathBuf;

    let is_scm = args.iter().any(|a| a == "--service-scm");
    let is_console = args.iter().any(|a| a == "--service-console");
    let is_install = args.iter().any(|a| a == "--install-service");
    let is_uninstall = args.iter().any(|a| a == "--uninstall-service");
    let is_diagnose = args.iter().any(|a| a == "--diagnose");

    if !is_scm && !is_console && !is_install && !is_uninstall && !is_diagnose {
        return None;
    }

    let volume = args
        .windows(2)
        .find(|w| w[0] == "--volume")
        .map(|w| w[1].clone());
    let db_path = args
        .windows(2)
        .find(|w| w[0] == "--db-path")
        .map(|w| PathBuf::from(&w[1]));
    let parent_pid = args
        .windows(2)
        .find(|w| w[0] == "--parent-pid")
        .and_then(|w| w[1].parse::<u32>().ok())
        .filter(|&p| p != 0);

    let res = if is_diagnose {
        rs_service::print_diagnose(db_path.as_deref())
    } else if is_install {
        std::env::current_exe()
            .and_then(|exe| rs_service::install_service(&exe, volume.as_deref(), db_path.as_deref()))
            .map(|_| ())
    } else if is_uninstall {
        rs_service::uninstall_service(false).map(|_| ())
    } else if is_scm {
        rs_service::run_scm(volume, db_path.or_else(|| Some(rs_service::default_db_path())))
    } else {
        if let Some(pid) = parent_pid {
            rs_service::spawn_parent_watchdog(pid);
        }
        rs_service::logging::init(false);
        rs_service::console_with_db(volume.as_deref(), db_path)
    };

    Some(if res.is_ok() { 0 } else { 1 })
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    #[cfg(windows)]
    if let Some(code) = try_dispatch_service_mode(&args) {
        std::process::exit(code);
    }

    let use_mock = args.iter().any(|a| a == "--mock");
    let volume_arg = args
        .windows(2)
        .find(|w| w[0] == "--volume")
        .map(|w| w[1].clone());

    let service_scope = if let Some(v) = volume_arg {
        ServiceScope::SingleVolume(v)
    } else {
        ServiceScope::AllFixed
    };

    let title = if use_mock {
        "rs-search (Mock 压测)"
    } else {
        "rs-search"
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([1080.0, 660.0])
            .with_min_inner_size([640.0, 380.0]),
        ..Default::default()
    };

    // 默认连接本机命名管道实盘服务（\\.\pipe\RsIndex.v1）；传入 --mock 可随时切回 100 万条虚拟索引压测。
    let client: Arc<dyn SearchClient> = if use_mock {
        Arc::new(MockSearchClient::new(1_000_000))
    } else {
        Arc::new(PipeSearchClient::default_pipe())
    };

    eframe::run_native(
        "rs-search",
        options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            configure_compact_style(&cc.egui_ctx);
            Ok(Box::new(ui::RsSearchApp::new(
                cc,
                client,
                !use_mock,
                service_scope,
            )))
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