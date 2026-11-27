//! Windows 桌面集成：系统托盘驻留 + 全局热键（Alt + Space）呼出/隐藏。
//! 关键工程细节：窗口隐藏时 winit 会休眠，事件回调内必须调用 `ctx.request_repaint()` 唤醒 UI 线程。

use std::sync::mpsc;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy)]
pub enum DesktopEvent {
    ToggleWindow,
    ShowWindow,
    QuitApp,
}

pub struct DesktopIntegration {
    _tray_icon: Option<TrayIcon>,
    _hotkey_manager: Option<GlobalHotKeyManager>,
    rx: mpsc::Receiver<DesktopEvent>,
    pub hotkey_label: String,
    pub init_notice: Option<String>,
}

impl DesktopIntegration {
    pub fn init(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel::<DesktopEvent>();
        let mut notices = Vec::new();

        // 1. 构建系统托盘与右键菜单
        let menu = Menu::new();
        let item_toggle = MenuItem::new("显示 / 隐藏 (Alt+Space)", true, None);
        let item_quit = MenuItem::new("退出 rs-search", true, None);
        let toggle_id: MenuId = item_toggle.id().clone();
        let quit_id: MenuId = item_quit.id().clone();
        let _ = menu.append(&item_toggle);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        let tray_icon = match build_rgba_icon() {
            Ok(icon) => match TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("rs-search — 极速本地搜索 (Alt+Space)")
                .with_icon(icon)
                .build()
            {
                Ok(t) => Some(t),
                Err(e) => {
                    notices.push(format!("托盘初始化失败: {e}"));
                    None
                }
            },
            Err(e) => {
                notices.push(format!("托盘图标生成失败: {e}"));
                None
            }
        };

        // 监听托盘左键单击/双击
        {
            let tx_tray = tx.clone();
            let ctx_tray = ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => {
                    let _ = tx_tray.send(DesktopEvent::ToggleWindow);
                    ctx_tray.request_repaint();
                }
                _ => {}
            }));
        }

        // 监听托盘菜单事件
        {
            let tx_menu = tx.clone();
            let ctx_menu = ctx.clone();
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                if event.id == toggle_id {
                    let _ = tx_menu.send(DesktopEvent::ShowWindow);
                    ctx_menu.request_repaint();
                } else if event.id == quit_id {
                    let _ = tx_menu.send(DesktopEvent::QuitApp);
                    ctx_menu.request_repaint();
                }
            }));
        }

        // 2. 注册全局热键：默认 Alt + Space（若被占用可回退至 Ctrl + Shift + Space）
        let mut hotkey_label = "Alt+Space".to_owned();
        let hotkey_manager = match GlobalHotKeyManager::new() {
            Ok(mgr) => {
                let primary = HotKey::new(Some(Modifiers::ALT), Code::Space);
                let fallback =
                    HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
                let registered_id = if mgr.register(primary).is_ok() {
                    Some(primary.id())
                } else if mgr.register(fallback).is_ok() {
                    hotkey_label = "Ctrl+Shift+Space".to_owned();
                    Some(fallback.id())
                } else {
                    notices.push("全局热键 Alt+Space / Ctrl+Shift+Space 均被其他程序占用".to_owned());
                    None
                };

                if let Some(target_id) = registered_id {
                    let tx_hk = tx.clone();
                    let ctx_hk = ctx.clone();
                    GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
                        if ev.id == target_id && ev.state == HotKeyState::Pressed {
                            let _ = tx_hk.send(DesktopEvent::ToggleWindow);
                            ctx_hk.request_repaint();
                        }
                    }));
                }
                Some(mgr)
            }
            Err(e) => {
                notices.push(format!("全局热键管理器初始化失败: {e}"));
                None
            }
        };

        Self {
            _tray_icon: tray_icon,
            _hotkey_manager: hotkey_manager,
            rx,
            hotkey_label,
            init_notice: if notices.is_empty() {
                None
            } else {
                Some(notices.join("；"))
            },
        }
    }

    pub fn poll_events(&self) -> Vec<DesktopEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            events.push(ev);
        }
        events
    }
}

/// 纯代码生成 16x16 放大镜风格 RGBA 托盘图标，零外部图片资源依赖。
fn build_rgba_icon() -> Result<Icon, tray_icon::BadIcon> {
    const W: usize = 16;
    const H: usize = 16;
    let mut rgba = vec![0u8; W * H * 4];
    for y in 0..H {
        for x in 0..W {
            let idx = (y * W + x) * 4;
            let dx = x as f32 - 6.5;
            let dy = y as f32 - 6.5;
            let dist = (dx * dx + dy * dy).sqrt();
            let is_ring = (3.4..=5.4).contains(&dist);
            let is_handle = x >= 10 && y >= 10 && (x as i32 - y as i32).abs() <= 1;
            if is_ring || is_handle {
                // 清爽的科技蓝 (#2B7DE9)
                rgba[idx] = 0x2B;
                rgba[idx + 1] = 0x7D;
                rgba[idx + 2] = 0xE9;
                rgba[idx + 3] = 0xFF;
            }
        }
    }
    Icon::from_rgba(rgba, W as u32, H as u32)
}