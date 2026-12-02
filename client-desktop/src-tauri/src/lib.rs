//! Tauri v2 command layer for Waystone Desktop (macOS & Windows).

mod config;
mod controller;
mod keymap;
mod signal;

use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{Manager, State};
use tokio::sync::oneshot;

use waystone_proto::device::{DeviceId, VideoCodec};
use waystone_proto::input::{InputEvent, MouseButton};
use waystone_proto::signal::SessionControl;

use crate::config::SavedForwardRule;
use crate::controller::{AppSnapshot, ControllerCmd, ControllerHandle};

#[tauri::command]
fn get_snapshot(state: State<'_, ControllerHandle>) -> AppSnapshot {
    state.snapshot()
}

#[tauri::command]
async fn pair_device(
    state: State<'_, ControllerHandle>,
    uri: String,
    name: Option<String>,
) -> Result<AppSnapshot, String> {
    state.pair(&uri, name).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn unpair_device(state: State<'_, ControllerHandle>) -> Result<AppSnapshot, String> {
    state.unpair().map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn reconnect_pool(state: State<'_, ControllerHandle>) {
    let _ = state.tx.send(ControllerCmd::Reload);
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn connect_host(
    state: State<'_, ControllerHandle>,
    target_id: String,
    headless: bool,
    codec: String,
    width: u32,
    height: u32,
    fps: u32,
    audio: bool,
    video_channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let codec = match codec.as_str() {
        "h265" | "hevc" => VideoCodec::H265,
        _ => VideoCodec::H264,
    };
    state
        .tx
        .send(ControllerCmd::StartSession {
            target: DeviceId::new(target_id),
            headless,
            codec,
            width,
            height,
            fps,
            audio,
            video_channel,
        })
        .map_err(|_| "controller task is not running".to_string())
}

#[tauri::command]
fn disconnect_session(state: State<'_, ControllerHandle>, lock_screen: bool) {
    let _ = state.tx.send(ControllerCmd::Disconnect { lock_screen });
}

#[tauri::command]
fn request_keyframe(state: State<'_, ControllerHandle>) {
    let _ = state
        .tx
        .send(ControllerCmd::SendControl(SessionControl::RequestKeyframe));
}

#[tauri::command]
fn set_frame_rate(state: State<'_, ControllerHandle>, fps: u32) {
    let _ = state
        .tx
        .send(ControllerCmd::SendControl(SessionControl::SetFrameRate {
            fps,
        }));
}

#[tauri::command]
fn set_resolution(state: State<'_, ControllerHandle>, width: u32, height: u32) {
    let _ = state
        .tx
        .send(ControllerCmd::SendControl(SessionControl::SetResolution {
            width,
            height,
        }));
}

#[tauri::command]
fn set_audio_enabled(state: State<'_, ControllerHandle>, enabled: bool) {
    let _ = state.tx.send(ControllerCmd::SendControl(
        SessionControl::SetAudioEnabled { enabled },
    ));
}

#[tauri::command]
async fn add_port_forward(
    state: State<'_, ControllerHandle>,
    local_port: u16,
    remote_port: u16,
) -> Result<u16, String> {
    let (tx, rx) = oneshot::channel();
    state
        .tx
        .send(ControllerCmd::AddForward {
            local_port,
            remote_port,
            reply: tx,
        })
        .map_err(|_| "controller task is not running".to_string())?;
    rx.await
        .map_err(|_| "session ended".to_string())?
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn remove_port_forward(state: State<'_, ControllerHandle>, local_port: u16) {
    let _ = state.tx.send(ControllerCmd::RemoveForward { local_port });
}

#[tauri::command]
fn save_forward_rules(
    state: State<'_, ControllerHandle>,
    peer_id: String,
    rules: Vec<SavedForwardRule>,
) -> Result<AppSnapshot, String> {
    state
        .save_forward_rules(&peer_id, rules)
        .map_err(|e| format!("{e:#}"))
}

// MARK: Low-latency input commands (bypass pool loop)

fn push_input(state: &State<'_, ControllerHandle>, reliable: bool, event: InputEvent) {
    let guard = state
        .active_engine
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(engine) = guard.as_ref() {
        let mut buf = Vec::with_capacity(16);
        event.encode(&mut buf);
        engine.send_input(reliable, buf);
    }
}

#[tauri::command]
fn send_mouse_move(state: State<'_, ControllerHandle>, x: f64, y: f64) {
    let nx = (x.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    let ny = (y.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    push_input(&state, false, InputEvent::MouseMove { x: nx, y: ny });
}

#[tauri::command]
fn send_mouse_button(state: State<'_, ControllerHandle>, button: u8, down: bool, x: f64, y: f64) {
    let Some(button) = MouseButton::from_u8(button) else {
        return;
    };
    let nx = (x.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    let ny = (y.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    push_input(
        &state,
        true,
        InputEvent::MouseButton {
            button,
            down,
            x: nx,
            y: ny,
        },
    );
}

#[tauri::command]
fn send_mouse_wheel(state: State<'_, ControllerHandle>, dx: i16, dy: i16) {
    push_input(&state, true, InputEvent::MouseWheel { dx, dy });
}

#[tauri::command]
fn send_key(state: State<'_, ControllerHandle>, code: String, down: bool, modifiers: u8) {
    if let Some(hid) = keymap::dom_code_to_hid(&code) {
        push_input(
            &state,
            true,
            InputEvent::Key {
                code: hid,
                down,
                modifiers,
            },
        );
    }
}

#[tauri::command]
fn release_all_input(state: State<'_, ControllerHandle>) {
    push_input(&state, true, InputEvent::ReleaseAll);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "waystone_desktop_lib=info,waystone_rtc=warn".into()),
        )
        .try_init();

    tauri::Builder::default()
        .setup(|app| {
            let handle = ControllerHandle::start(app.handle().clone());
            app.manage(handle);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            pair_device,
            unpair_device,
            reconnect_pool,
            connect_host,
            disconnect_session,
            request_keyframe,
            set_frame_rate,
            set_resolution,
            set_audio_enabled,
            add_port_forward,
            remove_port_forward,
            save_forward_rules,
            send_mouse_move,
            send_mouse_button,
            send_mouse_wheel,
            send_key,
            release_all_input,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Waystone desktop");
}
