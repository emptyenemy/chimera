//! Tauri owns the desktop window and tray, while host.rs owns the network modules.
use crate::{
    Context, host,
    ipc::web::{self, Access, Request},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{
    AppHandle, Manager, WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

#[tauri::command]
async fn chimera(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, Context>,
    request: Request,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Unknown webview".into());
    }
    let ctx = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || match request.method.as_str() {
        "open_url" | "tg_open_link" => {
            let url = if request.method == "tg_open_link" {
                ctx.run(&["tg".into(), "link".into()])
                    .ok()
                    .and_then(|v| v["link"].as_str().map(str::to_owned))
            } else {
                request
                    .args
                    .first()
                    .and_then(Value::as_str)
                    .and_then(|s| url::Url::parse(s).ok())
                    .filter(|url| {
                        url.scheme() == "https"
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                    .map(String::from)
            };
            if let Some(url) = url
                && open::that_detached(url).is_ok()
            {
                return json!({"ok":true,"data":null});
            }
            json!({"ok":false,"error":"Could not open link"})
        }
        _ => web::reply(&ctx, request, Access::Local),
    })
    .await
    .map_err(|_| "Desktop worker stopped".to_string())
}

#[tauri::command]
fn ui_ready(window: tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Unknown webview".into());
    }
    host::WINDOW_DRAWN.store(true, Ordering::Release);
    Ok(())
}

#[tauri::command]
async fn local_access(
    window: tauri::WebviewWindow,
    lan: tauri::State<'_, crate::lan::Server>,
    state: tauri::State<'_, Context>,
    action: String,
    address: Option<std::net::Ipv4Addr>,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Unknown webview".into());
    }
    lan.command(state.inner(), &action, address)
        .await
        .map_err(|e| e.to_string())
}

fn tray(app: &AppHandle, ru: bool) -> tauri::Result<()> {
    let open = MenuItem::with_id(
        app,
        "show",
        if ru {
            "Открыть Chimera"
        } else {
            "Open Chimera"
        },
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(
        app,
        "quit",
        if ru { "Выйти" } else { "Quit" },
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    TrayIconBuilder::with_id("chimera")
        .icon_templated(tauri::image::Image::from_bytes(include_bytes!(
            "../assets/logo/chimera.png"
        ))?)
        .tooltip("Chimera")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show(app),
            "quit" => app.exit(0),
            _ => (),
        })
        .on_tray_icon_event(|icon, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show(icon.app_handle())
            }
        })
        .build(app)?;
    Ok(())
}

pub fn launch(ctx: Context) -> Result<()> {
    let ru = ctx.lang == "ru";
    let hidden = std::env::args_os().any(|arg| arg == "--tray");
    let app = tauri::Builder::default()
        .manage(ctx)
        .manage(crate::lan::Server::default())
        .manage(AtomicBool::new(false))
        .invoke_handler(tauri::generate_handler![chimera, ui_ready, local_access])
        .on_window_event(|w, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && !host::closing()
                && w.state::<AtomicBool>().load(Ordering::Acquire)
                && crate::config::load(&w.state::<Context>())
                    .is_ok_and(|v| v["close_to_tray"] == true)
            {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .setup(move |app| {
            let tray_available = tray(app.handle(), ru).is_ok();
            app.state::<AtomicBool>()
                .store(tray_available, Ordering::Release);
            if !hidden || !tray_available {
                show(app.handle());
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if host::closing() {
                        handle.exit(0);
                        break;
                    }
                    if host::take_show() {
                        show(&handle);
                    }
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())?;
    // Return through the owner so trials, children and PAC are always cleaned up.
    let code = app.run_return(|app, e| {
        if let tauri::RunEvent::Exit = e {
            app.state::<crate::lan::Server>().stop();
            host::WINDOW_DRAWN.store(false, Ordering::Release);
        }
    });
    ensure!(code == 0, "Tauri exit {code}");
    Ok(())
}
